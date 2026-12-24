#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `packages/provider-fx/src/server/status.test.ts`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_core::server_snapshot_probe::Sleep;
use crate::server_status::SpawnAndCollectFn;

const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

fn enabled() -> FxSettings {
    FxSettings {
        enabled: true,
        ..FxSettings::default()
    }
}

/// `fx status --json` from fx 0.0.15, trimmed to the fields T3 reads plus a few it ignores.
fn status(auth: &str, fields: Value) -> String {
    let mut status = json!({
        "kind": "status", "model": "default", "auth": auth, "auth_refreshable": false,
    });
    for (name, value) in fields.as_object().unwrap() {
        status[name] = value.clone();
    }
    status.to_string()
}

fn signed(auth: &str) -> String {
    status(auth, json!({}))
}

fn models(ids: &[&str]) -> String {
    json!({ "kind": "models", "count": ids.len(), "private_models_hidden": false, "ids": ids })
        .to_string()
}

fn gateway_models() -> String {
    models(&["anthropic/claude-sonnet-5.5", "anthropic/claude-opus-5.5"])
}

fn signed_out_listing() -> String {
    json!({
        "kind": "models",
        "error": "could not list models: AuthenticationRejected",
        "code": "AuthenticationRejected",
    })
    .to_string()
}

fn without_timeouts(spawn_and_collect: SpawnAndCollectFn) -> ProbeCommands {
    ProbeCommands {
        spawn_and_collect,
        sleep: Arc::new(|_| std::future::pending().boxed()),
    }
}

type Outputs<'a> = Vec<(&'a str, String)>;

struct Check {
    profile_providers: Vec<&'static str>,
    /// `None` never answers.
    version_delay: Option<Duration>,
    profile_in_fx_home: bool,
}

impl Default for Check {
    fn default() -> Self {
        Self {
            profile_providers: Vec::new(),
            version_delay: Some(Duration::ZERO),
            profile_in_fx_home: false,
        }
    }
}

impl Check {
    /// `check`: answers `fx` invocations keyed by `FX_PROVIDER` and arguments, and returns the
    /// draft with those keys, sorted.
    async fn run(self, outputs: Outputs<'_>) -> (Value, Vec<String>) {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path().join(if self.profile_in_fx_home {
            "fx-home"
        } else {
            ".fx"
        });
        std::fs::create_dir(&profile).unwrap();
        let providers: Map<String, Value> = self
            .profile_providers
            .iter()
            .map(|id| ((*id).to_owned(), json!({ "protocol": "x" })))
            .collect();
        std::fs::write(
            profile.join("settings.json"),
            json!({ "providers": providers }).to_string(),
        )
        .unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut environment = HashMap::from([("HOME".to_owned(), text(home.path()))]);
        if self.profile_in_fx_home {
            environment.insert("FX_HOME".to_owned(), text(&profile));
        }

        let outputs: HashMap<String, String> = outputs
            .into_iter()
            .map(|(key, output)| (key.to_owned(), output))
            .collect();
        let invoked = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&invoked);
        // The clock runs only while `--version` does: whichever of its answer and its deadline comes
        // first ends it.
        let version_delay = self.version_delay;
        let deadline = Arc::new(Mutex::new(None));
        let first_deadline = Arc::clone(&deadline);
        let sleep: Sleep = Arc::new(move |timeout| {
            let is_version = first_deadline.lock().unwrap().replace(timeout).is_none();
            if is_version && version_delay.is_none_or(|delay| delay >= timeout) {
                std::future::ready(()).boxed()
            } else {
                std::future::pending().boxed()
            }
        });
        let spawn: SpawnAndCollectFn = Arc::new(move |_, args, env, _| {
            let args = args.join(" ");
            let backend = env.get("FX_PROVIDER").cloned().unwrap_or_default();
            let key = format!("{backend} {args}");
            record.lock().unwrap().push(key.clone());
            let version = args == "--version";
            let stdout = if version {
                Some("fx 0.0.15\n".to_owned())
            } else {
                outputs.get(&key).cloned()
            };
            let deadline = Arc::clone(&deadline);
            Box::pin(async move {
                let timeout = deadline.lock().unwrap().unwrap_or_default();
                if version && version_delay.is_none_or(|delay| delay >= timeout) {
                    std::future::pending::<()>().await;
                }
                Ok(CommandResult {
                    code: if stdout.is_none() { 2 } else { 0 },
                    stdout: stdout.unwrap_or_default(),
                    stderr: String::new(),
                })
            })
        });
        let commands = ProbeCommands {
            spawn_and_collect: spawn,
            sleep,
        };
        let draft = check_fx_provider_status(&commands, &enabled(), &environment, CHECKED_AT).await;
        let mut invoked = invoked.lock().unwrap().clone();
        invoked.sort();
        (Value::Object(draft), invoked)
    }
}

async fn check(outputs: Outputs<'_>) -> Value {
    Check::default().run(outputs).await.0
}

fn only_gateway() -> Outputs<'static> {
    vec![
        ("gateway status --json", signed("fx login")),
        ("gateway models --json", gateway_models()),
        ("codex status --json", signed("missing")),
        ("grok status --json", signed("missing")),
    ]
}

fn with_status(mut outputs: Outputs<'static>, status: String) -> Outputs<'static> {
    outputs.push((" status --json", status));
    outputs
}

fn column(rows: &Value, name: &str) -> Vec<Value> {
    let rows = rows.as_array().unwrap();
    rows.iter().map(|row| row[name].clone()).collect()
}

// status.test.ts:118 "gives `fx --version` 10 s when it answers after 6 s"
#[tokio::test]
async fn gives_fx_version_ten_seconds_when_it_answers_after_six() {
    let check = Check {
        version_delay: Some(Duration::from_secs(6)),
        ..Check::default()
    };
    let (draft, invoked) = check
        .run(with_status(only_gateway(), signed("fx login")))
        .await;
    assert_eq!(draft["status"], "ready");
    assert_eq!(draft["version"], "0.0.15");
    assert_eq!(draft.get("message"), None);
    assert_eq!(
        invoked,
        [
            " --version",
            " status --json",
            "codex status --json",
            "gateway models --json",
            "gateway status --json",
            "grok status --json",
        ]
    );
}

// status.test.ts:118 "gives `fx --version` 10 s when it never answers"
#[tokio::test]
async fn gives_fx_version_ten_seconds_when_it_never_answers() {
    let check = Check {
        version_delay: None,
        ..Check::default()
    };
    let (draft, invoked) = check
        .run(with_status(only_gateway(), signed("fx login")))
        .await;
    assert_eq!(draft["status"], "error");
    assert_eq!(draft["version"], Value::Null);
    assert_eq!(draft["message"], "Failed to run `fx --version`.");
    assert_eq!(invoked, [" --version"]);
}

// status.test.ts:167 "lists each backend's models and marks signed-out backends"
#[tokio::test]
async fn lists_each_backends_models_and_marks_signed_out_backends() {
    let check = Check {
        profile_providers: vec!["local"],
        ..Check::default()
    };
    let (draft, invoked) = check
        .run(vec![
            (
                " status --json",
                status(
                    "chatgpt subscription",
                    json!({ "model": "gpt-5.5", "model_source": "Codex subscription" }),
                ),
            ),
            ("gateway status --json", signed("fx login")),
            ("gateway models --json", gateway_models()),
            ("codex status --json", signed("chatgpt subscription")),
            ("codex models --json", models(&["gpt-5.5", "gpt-5.4-mini"])),
            ("grok status --json", signed("missing")),
            (
                "local status --json",
                status(
                    "missing",
                    json!({ "auth_help": "The configured provider credential is unavailable." }),
                ),
            ),
        ])
        .await;
    // Never `fx acp`, which saves a session; signed-out backends list nothing.
    assert_eq!(
        invoked,
        [
            " --version",
            " status --json",
            "codex models --json",
            "codex status --json",
            "gateway models --json",
            "gateway status --json",
            "grok status --json",
            "local status --json",
        ]
    );
    assert_eq!(draft["status"], "ready");
    assert_eq!(
        draft["auth"],
        json!({ "status": "authenticated", "label": "chatgpt subscription" })
    );
    let listed: Vec<Value> = draft["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| json!([model["slug"], model["name"], model["subProvider"]]))
        .collect();
    assert_eq!(
        Value::from(listed),
        json!([
            ["default", "Default (gpt-5.5)", null],
            [
                "gateway:anthropic/claude-sonnet-5.5",
                "anthropic/claude-sonnet-5.5",
                "Vercel AI Gateway",
            ],
            [
                "gateway:anthropic/claude-opus-5.5",
                "anthropic/claude-opus-5.5",
                "Vercel AI Gateway",
            ],
            ["codex:gpt-5.5", "gpt-5.5", "Codex subscription"],
            ["codex:gpt-5.4-mini", "gpt-5.4-mini", "Codex subscription"],
        ])
    );
    assert_eq!(
        draft["subProviders"],
        json!([
            { "name": "Vercel AI Gateway" },
            { "name": "Codex subscription" },
            {
                "name": "Grok subscription",
                "unavailableReason": "Signed out. Run `fx login grok` on this machine.",
            },
            {
                "name": "local",
                "unavailableReason": "The configured provider credential is unavailable.",
            },
        ])
    );
    assert!(draft.get("versionAdvisory").is_some());
}

// status.test.ts:226 "reads configured backends from the profile `FX_HOME` names"
#[tokio::test]
async fn reads_configured_backends_from_the_profile_fx_home_names() {
    let check = Check {
        profile_providers: vec!["local"],
        profile_in_fx_home: true,
        ..Check::default()
    };
    let mut outputs = with_status(only_gateway(), signed("fx login"));
    outputs.push(("local status --json", signed("fx login")));
    outputs.push(("local models --json", models(&[])));
    let (draft, _) = check.run(outputs).await;
    assert_eq!(
        column(&draft["subProviders"], "name"),
        [
            "Vercel AI Gateway",
            "Codex subscription",
            "Grok subscription",
            "local",
        ]
    );
}

// status.test.ts:250 "stays usable while fx's default backend is signed out"
#[tokio::test]
async fn stays_usable_while_fxs_default_backend_is_signed_out() {
    let outputs = || {
        vec![
            (
                " status --json",
                status("missing", json!({ "model": "spacexai/grok-4.7" })),
            ),
            ("gateway models --json", gateway_models()),
            ("codex status --json", signed("chatgpt subscription")),
            ("codex models --json", models(&["gpt-5.5"])),
            ("grok status --json", signed("missing")),
        ]
    };
    let codex = json!({ "status": "authenticated", "label": "Codex subscription" });
    let mut signed_out = outputs();
    signed_out.push(("gateway status --json", signed("missing")));
    let draft = check(signed_out).await;
    assert_eq!(draft["status"], "warning");
    assert_eq!(draft["auth"], codex);
    assert_eq!(
        draft["message"],
        "fx's default backend, Vercel AI Gateway, is signed out. Pick a model on another backend or sign in."
    );
    // The gateway lists its public catalog signed out, but none of it can run.
    assert_eq!(
        column(&draft["models"], "slug"),
        ["default", "codex:gpt-5.5"]
    );

    // An earlier backend whose sign-in fx could not report does not hide Codex's.
    assert_eq!(check(outputs()).await["auth"], codex);
}

// status.test.ts:287 "offers Full access only when `fx status` lists that mode"
#[tokio::test]
async fn offers_full_access_only_when_fx_status_lists_that_mode() {
    // fx 0.0.13 lists no modes and has no full-access mode.
    let without_modes = check(with_status(only_gateway(), signed("fx login"))).await;
    assert_eq!(
        without_modes["supportedRuntimeModes"],
        json!(["approval-required", "auto"])
    );
    let modes = json!({ "modes": [{ "id": "auto" }, { "id": "ask" }, { "id": "full-access" }] });
    let with_modes = check(with_status(only_gateway(), status("fx login", modes))).await;
    assert_eq!(
        with_modes["supportedRuntimeModes"],
        json!(["approval-required", "auto", "full-access"])
    );
}

// status.test.ts:313 "reports a machine signed out of every backend"
#[tokio::test]
async fn reports_a_machine_signed_out_of_every_backend() {
    let signed_out = check(vec![
        (
            " status --json",
            status("missing", json!({ "model": "spacexai/grok-4.7" })),
        ),
        ("gateway status --json", signed("missing")),
        ("codex status --json", signed("missing")),
        ("codex models --json", signed_out_listing()),
        ("grok status --json", signed("missing")),
    ])
    .await;
    assert_eq!(signed_out["status"], "error");
    assert_eq!(signed_out["auth"]["status"], "unauthenticated");
    assert_eq!(signed_out["message"], "Run `fx login` to sign in.");

    // An fx whose status output T3 cannot read is not reported as signed out.
    let unknown = check(vec![(" status --json", "not json".to_owned())]).await;
    assert_eq!(unknown["status"], "warning");
    assert_eq!(unknown["auth"]["status"], "unknown");
}

// status.test.ts:333 "treats `fx models` output without ids as a failed listing"
#[tokio::test]
async fn treats_fx_models_output_without_ids_as_a_failed_listing() {
    let outputs = |gateway_models: String| {
        vec![
            (" status --json", signed("fx login")),
            ("gateway status --json", signed("fx login")),
            ("gateway models --json", gateway_models),
            ("codex status --json", signed("chatgpt subscription")),
            ("codex models --json", models(&["gpt-5.5"])),
            ("grok status --json", signed("missing")),
        ]
    };
    let reshaped = json!({ "kind": "models", "models": [] }).to_string();
    let reshaped = check(outputs(reshaped)).await;
    assert_eq!(reshaped["status"], "warning");
    assert_eq!(
        column(&reshaped["models"], "slug"),
        ["default", "codex:gpt-5.5"]
    );
    // The server keeps the gateway's earlier models, which can still run.
    assert_eq!(
        reshaped["subProviders"][0],
        json!({ "name": "Vercel AI Gateway" })
    );

    assert_eq!(check(outputs(models(&[]))).await["status"], "ready");
}

// status.test.ts:361 "reads fx's default backend and model in the thread's folder"
#[tokio::test]
async fn reads_fxs_default_backend_and_model_in_the_threads_folder() {
    for (fields, backend, model) in [
        (
            json!({ "model": "openai/gpt-5.5" }),
            "gateway",
            "openai/gpt-5.5",
        ),
        (
            json!({ "model": "gpt-5.5", "model_source": "Codex subscription" }),
            "codex",
            "gpt-5.5",
        ),
        (
            json!({ "model": "llama3", "model_source": "local" }),
            "local",
            "llama3",
        ),
    ] {
        let cwds = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&cwds);
        let stdout = status("fx login", fields);
        let spawn: SpawnAndCollectFn = Arc::new(move |_, _, _, cwd| {
            record.lock().unwrap().push(cwd);
            Box::pin(std::future::ready(Ok(CommandResult {
                stdout: stdout.clone(),
                stderr: String::new(),
                code: 0,
            })))
        });
        let choice = read_fx_default_choice(
            &without_timeouts(spawn),
            &enabled(),
            &HashMap::new(),
            "/work/project",
        )
        .await;
        assert_eq!(
            choice,
            Some(FxModelChoice {
                backend: Some(backend.to_owned()),
                model: model.to_owned(),
            })
        );
        assert_eq!(*cwds.lock().unwrap(), [Some("/work/project".to_owned())]);
    }
}

#[tokio::test]
async fn reports_a_disabled_a_missing_and_a_failing_fx() {
    let answer = |answer: Result<CommandResult, String>| {
        without_timeouts(Arc::new(move |_, _, _, _| {
            Box::pin(std::future::ready(answer.clone()))
        }))
    };
    let failing = CommandResult {
        stdout: "mise 2.0.0".to_owned(),
        stderr: String::new(),
        code: 1,
    };
    for (settings, output, installed, status, message) in [
        (
            FxSettings::default(),
            Err("not spawned".to_owned()),
            false,
            "disabled",
            "fx is disabled in Ortres settings.",
        ),
        (
            enabled(),
            Err("NotFound".to_owned()),
            false,
            "error",
            "fx is not installed or not on PATH.",
        ),
        (
            enabled(),
            Err("EACCES".to_owned()),
            true,
            "error",
            "Failed to run `fx --version`.",
        ),
        (
            enabled(),
            Ok(failing),
            true,
            "error",
            "fx is installed but failed to run.",
        ),
    ] {
        let draft =
            check_fx_provider_status(&answer(output), &settings, &HashMap::new(), CHECKED_AT).await;
        assert_eq!(draft["installed"], installed);
        assert_eq!(draft["version"], Value::Null);
        assert_eq!(draft["status"], status);
        assert_eq!(draft["message"], message);
        assert_eq!(draft["supportsTextGeneration"], false);
    }
}

#[test]
fn builds_the_initial_snapshot() {
    let checking = build_initial_fx_provider_snapshot(&enabled(), CHECKED_AT);
    assert_eq!(checking["installed"], true);
    assert_eq!(checking["status"], "warning");
    assert_eq!(checking["message"], "Checking fx CLI availability...");
    assert_eq!(checking["models"][0]["name"], "Default");
    let disabled = build_initial_fx_provider_snapshot(&FxSettings::default(), CHECKED_AT);
    assert_eq!(disabled["installed"], false);
    assert_eq!(disabled["status"], "disabled");
}
