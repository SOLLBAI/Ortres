use std::future::Future as _;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn recording() -> (
    OnCommand,
    Arc<Mutex<Vec<SourceControlCommand>>>,
    OnRefresh,
    Arc<AtomicUsize>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let refreshed = Arc::new(AtomicUsize::new(0));
    let refreshed_clone = Arc::clone(&refreshed);
    let on_command: OnCommand = Arc::new(move |command| {
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    let on_refresh: OnRefresh = Arc::new(move || {
        refreshed_clone.fetch_add(1, Ordering::SeqCst);
    });
    (on_command, seen, on_refresh, refreshed)
}

#[test]
fn recorded_settings_discovery_load_from_fixture() {
    let model = SourceControlModel::recorded();
    assert_eq!(model.view_state(), SourceControlViewState::Ready);
    assert_eq!(model.environment_id.as_deref(), Some("env-local"));
    assert_eq!(model.version_control_systems.len(), 2);
    assert_eq!(model.version_control_systems[0].label, "Git");
    assert!(model.version_control_systems[0].is_available());
    assert!(model.version_control_systems[1].is_coming_soon());

    let github = model.provider("github").unwrap();
    assert_eq!(github.label, "GitHub");
    assert_eq!(github.auth.status, AuthStatus::Authenticated);
    assert_eq!(github.auth.account.as_deref(), Some("dev@example.invalid"));
    assert_eq!(github.auth.label(), "Authenticated");
    assert!(model.is_provider_offered("github"));
    assert!(!model.is_provider_offered("gitlab"));
    assert!(
        model
            .provider_summary(github)
            .starts_with("Authenticated as ")
    );
    assert!(model.provider_summary(github).ends_with(" Ã‚Â· github.com"));

    let gitlab = model.provider("gitlab").unwrap();
    assert_eq!(gitlab.auth.status, AuthStatus::Unauthenticated);
    assert_eq!(gitlab.auth.label(), "Not authenticated");
    assert!(
        model
            .provider_summary(gitlab)
            .starts_with("GitLab is not authenticated on this server.")
    );

    assert_eq!(model.saved_hosts("github"), vec!["github.com".to_owned()]);
    let secret = model.host_token("github", "github.com").unwrap();
    assert!(secret.is_reference());
    assert!(has_token(Some(&secret)));
    assert!(!has_token(Some(&SecretValue::Text(String::new()))));
    assert!(!has_token(None));
}

#[test]
fn account_grouping_and_choices_match_the_web_logic() {
    let model = SourceControlModel::recorded();
    let github = model.provider("github").unwrap();
    let groups = group_host_accounts(&github.auth.accounts);
    assert_eq!(groups.len(), 2);

    let github_com = &groups[0];
    assert_eq!(github_com.host, "github.com");
    assert_eq!(
        github_com.active_account.as_deref(),
        Some("dev@example.invalid")
    );
    assert_eq!(
        github_com.selectable,
        vec![
            "dev@example.invalid".to_owned(),
            "release@example.invalid".to_owned()
        ]
    );
    assert_eq!(github_com.broken.len(), 1);
    assert_eq!(github_com.broken[0].account, "old@example.invalid");
    assert_eq!(github_com.broken[0].error.as_deref(), Some("token expired"));
    assert_eq!(github_com.environment_variable, None);

    let enterprise = &groups[1];
    assert_eq!(enterprise.host, "ghe.example.invalid");
    assert_eq!(
        enterprise.environment_variable.as_deref(),
        Some("GITHUB_ENTERPRISE_TOKEN")
    );
    assert!(enterprise.selectable.is_empty());
    assert_eq!(enterprise.active_account, None);

    let current = github.host_settings.hosts.clone();
    let same = next_host_account_choices(&current, "github.com", Some(true), None);
    assert_eq!(
        same.get("github.com")
            .and_then(|choice| choice.account.as_deref()),
        Some("release@example.invalid")
    );
    let removed = next_host_account_choices(&same, "github.com", Some(true), Some(None));
    assert!(removed.get("github.com").is_none());
    let enabled_default = next_host_account_choices(&BTreeMap::new(), "github.com", None, None);
    assert!(enabled_default.is_empty());
    let disabled = next_host_account_choices(&BTreeMap::new(), "github.com", Some(false), None);
    assert!(!disabled.get("github.com").unwrap().enabled);
}

#[test]
fn redaction_preserves_punctuation_and_is_deterministic() {
    let value = "dev@example.invalid";
    let redacted = redacted_placeholder(value);
    assert_eq!(redacted.chars().count(), value.chars().count());
    assert_eq!(redacted, redacted_placeholder(value));
    assert_ne!(redacted, value);
    for (original, hidden) in value.chars().zip(redacted.chars()) {
        if matches!(original, '@' | '.' | '-' | '_') {
            assert_eq!(original, hidden);
        } else {
            assert!(TOKEN_ALPHABET.contains(hidden));
        }
    }
}

#[test]
fn broken_tokens_and_pending_writes_revert_on_failure() {
    let mut model = SourceControlModel::recorded();
    let (on_command, seen, on_refresh, refreshed) = recording();
    assert_eq!(
        model.set_provider_offered("gitlab", true, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.is_provider_offered("gitlab"));
    match seen.lock().unwrap().last().unwrap() {
        SourceControlCommand::UpdateSettings {
            environment_id,
            patch,
        } => {
            assert_eq!(environment_id, "env-local");
            assert_eq!(
                patch["offeredSourceControlProviders"]["gitlab"],
                json!(true)
            );
        }
        other => panic!("unexpected command: {other:?}"),
    }
    assert_eq!(refreshed.load(Ordering::SeqCst), 1);
    assert_eq!(
        model.set_provider_offered("gitlab", true, &on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
    assert_eq!(seen.lock().unwrap().len(), 1);

    assert_eq!(
        model.save_host_choice(
            "github",
            "github.com",
            Some(false),
            None,
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert!(!model.provider("github").unwrap().host_settings.hosts["github.com"].enabled);

    assert_eq!(
        model.save_token("github", "github.com", "", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.saved_hosts("github").is_empty());
    assert_eq!(
        model.save_token(
            "github",
            " GitHub.com ",
            " new-token ",
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert_eq!(
        model.host_token("github", "github.com"),
        Some(SecretValue::Text("new-token".into()))
    );
    match seen.lock().unwrap().last().unwrap() {
        SourceControlCommand::UpdateSettings { patch, .. } => {
            assert_eq!(
                patch["sourceControlHosts"]["github"]["tokens"]["github.com"],
                json!("new-token")
            );
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let failure: OnCommand = Arc::new(|_| ActionOutcome::Failure("denied".into()));
    let before = model.offered_source_control_providers.clone();
    assert_eq!(
        model.set_provider_offered("gitlab", false, &failure, &on_refresh),
        ActionOutcome::Failure("denied".into())
    );
    assert_eq!(model.offered_source_control_providers, before);
    assert_eq!(model.toasts.len(), 1);
    assert_eq!(model.toasts[0].description.as_deref(), Some("denied"));
    assert!(model.pending_keys.is_empty());

    model.can_update_settings = false;
    assert_eq!(
        model.set_provider_offered("gitlab", false, &on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
    assert_eq!(
        model.scan_environment(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    model.pending_keys.insert("scan".into());
    assert_eq!(
        model.scan_environment(&on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
}

#[test]
fn writing_style_and_review_guides_follow_the_web_rules() {
    let mut model = SourceControlModel::recorded();
    let (on_command, seen, on_refresh, _) = recording();
    assert_eq!(model.writing_style.mode, WritingStyleMode::RepoConventions);
    assert!(model.writing_style.follow_change_request_templates);
    assert_eq!(
        model.writing_style.mode.next().as_str(),
        "conventional_commits"
    );
    assert_eq!(WritingStyleMode::Custom.label(), "Custom instructions");
    assert!(
        WritingStyleMode::Custom
            .description()
            .starts_with("Your instructions shape")
    );

    assert_eq!(
        model.set_writing_mode(WritingStyleMode::Custom, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.writing_style.mode, WritingStyleMode::Custom);
    match seen.lock().unwrap().last().unwrap() {
        SourceControlCommand::UpdateSettings { patch, .. } => {
            assert_eq!(patch["sourceControlWritingStyle"]["mode"], json!("custom"));
        }
        other => panic!("unexpected command: {other:?}"),
    }

    assert_eq!(
        model.set_custom_instructions("  Keep it short.  ", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.writing_style.custom_instructions, "Keep it short.");
    let count = seen.lock().unwrap().len();
    assert_eq!(
        model.set_custom_instructions("Keep it short.", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(seen.lock().unwrap().len(), count);

    model.writing_mixed = WritingMixed {
        mode: true,
        custom_instructions: true,
        follow_change_request_templates: false,
    };
    assert!(model.writing_mixed.writing_style_mixed());
    assert_eq!(
        model.apply_instructions_to_all("  Apply everywhere  ", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.writing_style.mode, WritingStyleMode::Custom);
    assert_eq!(model.writing_style.custom_instructions, "Apply everywhere");
    assert!(!model.writing_mixed.writing_style_mixed());

    assert_eq!(
        model.reset_writing_style(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.writing_style.mode, WritingStyleMode::RepoConventions);
    assert!(model.writing_style.custom_instructions.is_empty());

    assert_eq!(
        model.set_follow_templates(false, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(!model.writing_style.follow_change_request_templates);
    assert_eq!(
        model.reset_follow_templates(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.writing_style.follow_change_request_templates);

    assert_eq!(
        model.set_review_guides_enabled(false, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(!model.review_guides_enabled);
    assert_eq!(
        model.set_review_guides_enabled(true, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(
        model.set_review_guide_instructions("  Lead with risk.  ", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.review_guide_instructions, "Lead with risk.");
    assert_eq!(
        model.reset_review_guide_instructions(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.review_guide_instructions.is_empty());

    assert_eq!(
        model.cycle_source_control_writer_model(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(
        model.source_control_writer_model_selection,
        Some(ModelSelection {
            instance_id: "codex".into(),
            model: "gpt-6-luna".into()
        })
    );
    assert_eq!(
        model.cycle_source_control_writer_model(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(
        model
            .source_control_writer_model_selection
            .as_ref()
            .unwrap()
            .model,
        "gpt-6-astra"
    );
    assert_eq!(
        model.toggle_source_control_writer_model(false, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.source_control_writer_model_selection, None);
    assert_eq!(
        model.cycle_review_guide_model(&on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(
        model
            .review_guide_model_selection
            .as_ref()
            .unwrap()
            .instance_id,
        "codex"
    );
    assert_eq!(
        model.toggle_review_guide_model(false, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(model.review_guide_model_selection, None);

    let no_providers = SourceControlModel::from_fixture(&json!({
        "environmentId": "env-local",
        "sourceControlProviders": [],
        "versionControlSystems": []
    }));
    assert_eq!(no_providers.view_state(), SourceControlViewState::Empty);
    let mut no_providers = no_providers;
    assert_eq!(
        no_providers.toggle_source_control_writer_model(true, &on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
}

#[test]
fn pull_request_routing_summary_and_writes() {
    let mut model = SourceControlModel::recorded();
    assert_eq!(
        model.pull_request_routing_summary().as_deref(),
        Some("Studio machine read and act Ã‚Â· Office PC read PRs")
    );
    let (on_command, seen, on_refresh, _) = recording();
    assert_eq!(
        model.cycle_pull_request_routing_permission("env-office", &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert_eq!(
        match seen.lock().unwrap().last().unwrap() {
            SourceControlCommand::SetPullRequestRoutingPermission { permission, .. } => *permission,
            other => panic!("unexpected command: {other:?}"),
        },
        PullRequestPermission::ReadWrite
    );
    assert_eq!(
        model.environments[1].permission,
        PullRequestPermission::ReadWrite
    );
    assert_eq!(
        model.pull_request_routing_summary().as_deref(),
        Some("Studio machine, Office PC read and act")
    );

    let failure: OnCommand = Arc::new(|_| ActionOutcome::Failure("denied".into()));
    assert_eq!(
        model.cycle_pull_request_routing_permission("env-office", &failure, &on_refresh),
        ActionOutcome::Failure("denied".into())
    );
    assert_eq!(
        model.environments[1].permission,
        PullRequestPermission::ReadWrite
    );
    assert_eq!(
        model.toasts.last().unwrap().title.to_string(),
        "Could not save pull request routing permission"
    );

    model.environments[1].connected = false;
    assert_eq!(
        model.cycle_pull_request_routing_permission("env-office", &on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
    model.environments.truncate(1);
    assert_eq!(
        model.pull_request_routing_summary().as_deref(),
        Some("Studio machine read and act")
    );
}

#[test]
fn every_state_has_its_view() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let state = |patch: Value| {
        let mut fixture = value.clone();
        for (key, patch_value) in patch.as_object().unwrap() {
            fixture[key] = patch_value.clone();
        }
        SourceControlModel::from_fixture(&fixture).view_state()
    };
    assert_eq!(
        state(json!({ "isLoading": true })),
        SourceControlViewState::Loading
    );
    assert_eq!(
        state(json!({ "sourceControlProviders": [], "versionControlSystems": [] })),
        SourceControlViewState::Empty
    );
    assert_eq!(
        state(json!({ "error": "closed" })),
        SourceControlViewState::Failed
    );
    assert_eq!(
        state(json!({ "canRead": false })),
        SourceControlViewState::NoPermission
    );
    assert_eq!(
        state(json!({ "disconnected": true })),
        SourceControlViewState::NoEnvironment
    );
    assert_eq!(
        state(json!({ "environmentId": null })),
        SourceControlViewState::NoEnvironment
    );
}

#[test]
fn long_provider_lists_only_draw_near_the_viewport() {
    let mut value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let providers: Vec<Value> = (0..5000)
        .map(|index| {
            json!({
                "kind": format!("provider-{index}"),
                "label": format!("Provider {index}"),
                "status": "available",
                "executable": "cli",
                "auth": { "status": "unknown", "accounts": [] },
                "credentials": {
                    "cliName": "cli",
                    "cliLabel": "CLI",
                    "tokenEnvVar": "CLI_TOKEN",
                    "loginCommand": "cli auth login",
                    "tokenAccess": "read access",
                    "newTokenUrl": "https://example.invalid/token"
                },
                "hostSettings": {}
            })
        })
        .collect();
    value["sourceControlProviders"] = json!(providers);
    let model = SourceControlModel::from_fixture(&value);
    assert_eq!(model.providers.len(), 5000);
    let visible = model.visible_row_range(0.0, 720.0);
    let expected =
        ((720.0 + 2.0 * PROVIDER_OVERSCAN_PX) / ESTIMATED_PROVIDER_ROW_PX).ceil() as usize + 1;
    assert!(visible.len() <= expected);
    assert_eq!(visible.start, 0);
    let middle = model.visible_row_range(20_000.0, 720.0);
    assert!(middle.start > 0 && middle.end <= 5000 && middle.len() <= expected);
    assert!(model.visible_providers(0.0, 720.0).len() <= expected);
    assert_eq!(scroll_after(-10.0, 0.0, 5000), 0.0);
    assert_eq!(scroll_after(0.0, 120.0, 5000), 120.0);
    assert_eq!(
        scroll_after(0.0, 10_000_000.0, 2),
        2.0 * ESTIMATED_PROVIDER_ROW_PX
    );
}

#[test]
fn fixture_has_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "lin_api_",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden), "fixture mentions {forbidden}");
    }
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/SourceControlSettings.tsx",
        "apps/web/src/components/settings/SourceControlAccountSettings.tsx",
        "apps/web/src/components/settings/SourceControlTokenSettings.tsx",
        "apps/web/src/components/settings/SourceControlWritingSettings.tsx",
        "apps/web/src/components/settings/PullRequestRoutingSettings.tsx",
        "apps/web/src/components/settings/RedactedSensitiveText.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "packages/client-runtime/src/contractLabels.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::SERVER_ENVIRONMENT,
        copy::VERSION_CONTROL,
        copy::SOURCE_CONTROL_PROVIDERS,
        copy::RESCAN_SERVER_ENVIRONMENT,
        copy::RESCAN_GIT_AND_HOSTING,
        copy::SCAN,
        copy::CONNECT_ENVIRONMENT_TO_INSPECT,
        copy::COULD_NOT_SCAN_SERVER_ENVIRONMENT,
        copy::NOTHING_DETECTED_YET,
        copy::INSTALL_GIT_ON_SERVER,
        copy::OFFER_PROVIDER_WHEN_ADDING,
        copy::AUTHENTICATED,
        copy::NOT_AUTHENTICATED,
        copy::STATUS_UNKNOWN,
        copy::COMING_SOON,
        copy::CLICK_TO_REVEAL_ACCOUNT,
        copy::CLICK_TO_HIDE_ACCOUNT,
        copy::TOGGLE_SOURCE_CONTROL_ACCOUNT_VISIBILITY,
        copy::HIDDEN_ACCOUNT,
        copy::AVAILABLE,
        copy::OR_USE_OWN_CREDENTIALS,
        copy::SIGNED_IN_AS,
        copy::ACCOUNT,
        copy::USE_ACTIVE_LOGIN,
        copy::CREATE_A_TOKEN,
        copy::HOST,
        copy::TOKEN,
        copy::SAVE,
        copy::REMOVE,
        copy::COMMITS_AND_PULL_REQUESTS,
        copy::COMMIT_AND_PR_WRITING,
        copy::REPOSITORY_CONVENTIONS,
        copy::REPOSITORY_CONVENTIONS_DESCRIPTION,
        copy::CONVENTIONAL_COMMITS,
        copy::CONVENTIONAL_COMMITS_DESCRIPTION,
        copy::CUSTOM_INSTRUCTIONS,
        copy::CUSTOM_INSTRUCTIONS_DESCRIPTION,
        copy::MIXED,
        copy::WRITE_INSTRUCTIONS_FOR_SELECTED,
        copy::APPLY_INSTRUCTIONS_TO_ALL,
        copy::WRITE_CUSTOM_INSTRUCTIONS_FOR_ALL,
        copy::CUSTOM_COMMIT_AND_PR_INSTRUCTIONS,
        copy::CUSTOM_INSTRUCTIONS_PLACEHOLDER,
        copy::RESET_WRITING,
        copy::REVIEW_GUIDES,
        copy::REVIEW_GUIDES_DESCRIPTION,
        copy::REVIEW_GUIDE_MODEL,
        copy::REVIEW_GUIDE_MODEL_DESCRIPTION,
        copy::CONNECT_ENV_REVIEW_GUIDE_MODEL,
        copy::USE_SEPARATE_REVIEW_GUIDE_MODEL,
        copy::REVIEW_GUIDE_MODEL_NOT_SAVED,
        copy::REVIEW_GUIDE_INSTRUCTIONS,
        copy::REVIEW_GUIDE_INSTRUCTIONS_DESCRIPTION,
        copy::REVIEW_GUIDE_INSTRUCTIONS_PLACEHOLDER,
        copy::REVIEW_GUIDE_INSTRUCTIONS_MIXED_PLACEHOLDER,
        copy::RESET_REVIEW_GUIDE_INSTRUCTIONS,
        copy::FOLLOW_CHANGE_REQUEST_TEMPLATES,
        copy::FOLLOW_TEMPLATES_LABEL,
        copy::RESET_PR_TEMPLATES,
        copy::SOURCE_CONTROL_WRITER_MODEL,
        copy::SOURCE_CONTROL_WRITER_MODEL_DESCRIPTION,
        copy::CONNECT_ENV_WRITER_MODEL,
        copy::NO_TEXT_GENERATION_PROVIDERS,
        copy::SOURCE_CONTROL_WRITER_MODEL_NOT_SAVED,
        copy::USE_SEPARATE_WRITER_MODEL,
        copy::WRITER_MODEL_NOT_SAVED,
        copy::PR_ROUTING_OFF,
        copy::PR_ROUTING_READ,
        copy::PR_ROUTING_READ_WRITE,
        copy::PR_ROUTING_DESCRIPTION,
        copy::PR_ROUTING_SAVE_FAILED,
        copy::PR_ROUTING_TITLE,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_light_and_dark_and_all_states(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut models = vec![SourceControlModel::recorded()];
    for patch in [
        json!({ "isLoading": true }),
        json!({ "error": "The connection closed." }),
        json!({ "canRead": false }),
        json!({ "disconnected": true }),
        json!({ "sourceControlProviders": [], "versionControlSystems": [] }),
    ] {
        let mut fixture = value.clone();
        for (field, field_value) in patch.as_object().unwrap() {
            fixture[field] = field_value.clone();
        }
        models.push(SourceControlModel::from_fixture(&fixture));
    }
    for model in models {
        for theme in [Theme::light(), Theme::dark()] {
            let on_command: OnCommand = Arc::new(|_| ActionOutcome::Success);
            let on_refresh: OnRefresh = Arc::new(|| {});
            let opening =
                cx.update(|cx| open_screen(cx, theme, model.clone(), on_command, on_refresh));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the settings window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the source control screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
