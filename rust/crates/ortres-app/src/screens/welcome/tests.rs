use std::collections::BTreeMap;
use std::future::Future as _;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as C, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task
        .as_mut()
        .poll(&mut C::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("pending"),
    }
}

fn recording() -> (OnWelcomeCommand, Arc<Mutex<Vec<WelcomeCommand>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let on_command: OnWelcomeCommand = Arc::new(move |command| {
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    (on_command, seen)
}

fn candidate(path: &str, threads: u32, last: &str) -> Candidate {
    Candidate {
        environment_id: "env-local".into(),
        path: path.into(),
        title: "Demo".into(),
        git_remote_key: Some("demo".into()),
        git_repository: Some("demo".into()),
        has_git: true,
        thread_count: threads,
        last_active_at: Some(last.into()),
        project_id: None,
    }
}

#[test]
fn project_import_rules_match_the_web() {
    let now = parse_iso_ms("2026-12-30T12:00:00Z").unwrap();
    let recent = candidate("/work/recent", 3, "2026-12-29T10:00:00Z");
    let few = candidate("/work/few", 2, "2026-12-29T10:00:00Z");
    let old = candidate("/work/old", 5, "2026-10-01T09:00:00Z");
    let no_git = Candidate {
        has_git: false,
        git_remote_key: None,
        git_repository: None,
        ..candidate("/work/nogit", 4, "2026-12-29T10:00:00Z")
    };
    let (available, recent_list) = partition_onboarding_projects(
        &[recent.clone(), few.clone(), old.clone(), no_git.clone()],
        now,
    );
    assert_eq!(available.len(), 4);
    assert_eq!(recent_list, vec![recent.clone()]);
    let (groups, other) = group_onboarding_projects(&[
        recent.clone(),
        candidate("/work/other", 2, "2026-12-30T08:00:00Z"),
        old.clone(),
        no_git.clone(),
    ]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].thread_count, 10);
    assert_eq!(
        groups[0].last_active_at.as_deref(),
        Some("2026-12-30T08:00:00Z")
    );
    assert_eq!(other.len(), 1, "only the folder without Git");
    let mut map = BTreeMap::new();
    map.insert("a".to_owned(), "project-a");
    assert_eq!(
        resolve_onboarding_landing_project(&["a".into()], &map, &BTreeMap::new()),
        Some("project-a")
    );
    assert_eq!(split_onboarding_project_path("/work/app/").name, "app");
    assert_eq!(split_onboarding_project_path("/work/app/").parent, "/work/");
    assert_eq!(split_onboarding_project_path("C:\\").parent, "");
    assert_eq!(split_onboarding_project_path("plain").name, "plain");
    let projects = vec![(
        "env-local".to_owned(),
        "/work/existing".to_owned(),
        "p1".to_owned(),
    )];
    assert!(!is_new_onboarding_project(
        &projects,
        "env-local",
        &Candidate {
            path: "/work/existing/".into(),
            ..recent.clone()
        }
    ));
    assert!(is_new_onboarding_project(&projects, "env-local", &recent));
    assert_eq!(
        resolve_onboarding_project_id(
            &projects,
            "env-local",
            &Candidate {
                path: "/work/existing".into(),
                ..recent.clone()
            }
        )
        .as_deref(),
        Some("p1")
    );
    assert_eq!(
        onboarding_project_key("env-local", "/work/a"),
        "[\"env-local\",\"/work/a\"]"
    );
}

#[test]
fn provider_readiness_and_grouping_rules() {
    let model = WelcomeModel::recorded();
    let agents = model.agents();
    assert_eq!(agents.ready_count, 1);
    assert_eq!(agents.found.len(), 2);
    assert_eq!(agents.found[0].instance_id, "codex");
    assert_eq!(agents.found[1].instance_id, "pi");
    assert_eq!(agents.available.len(), 2);
    assert!(agents.checking, "Claude Code is still being checked");
    let codex = &model.providers[0];
    assert_eq!(welcome_agent_state(codex), ProviderState::Ready);
    assert!(!codex_needs_setup(codex));
    let claude = &model.providers[1];
    assert_eq!(provider_state(claude), ProviderState::Checking);
    assert_eq!(
        resolve_install_command("claudeAgent", "windows").as_deref(),
        Some("irm https://claude.ai/install.ps1 | iex")
    );
    assert_eq!(
        resolve_install_command("claudeAgent", "linux").as_deref(),
        Some("curl -fsSL https://claude.ai/install.sh | bash")
    );
    assert_eq!(resolve_install_command("grok", "linux"), None);
    assert_eq!(
        resolve_login_command(codex, "linux").as_deref(),
        Some("/opt/codex login")
    );
    let mut custom = codex.clone();
    custom.binary_path = "/opt/my codex".into();
    assert_eq!(
        quote_provider_binary(&custom.binary_path, "codex", "linux"),
        "'/opt/my codex'"
    );
    assert_eq!(
        quote_provider_binary(&custom.binary_path, "codex", "windows"),
        "& '/opt/my codex'"
    );
    assert_eq!(
        quote_provider_binary("C:\\Tools\\codex.exe", "codex", "windows"),
        "C:\\Tools\\codex.exe"
    );
    assert_eq!(
        quote_provider_binary("~/bin/claude", "claude", "linux"),
        "~/'bin/claude'"
    );
    let broken = &model.providers[3];
    assert!(is_broken_version(broken));
    assert_eq!(welcome_agent_state(broken), ProviderState::Attention);
    assert_eq!(cli_terminal_step(broken), CliTerminalStep::Done);
    let mut install = claude.clone();
    install.installed = false;
    install.status = "warning".into();
    install.auth_status = "unknown".into();
    install.enabled = true;
    assert_eq!(provider_state(&install), ProviderState::Checking);
    install.auth_status = "unauthenticated".into();
    assert_eq!(provider_state(&install), ProviderState::Install);
    let mut codex_unsigned = codex.clone();
    codex_unsigned.auth_status = "unauthenticated".into();
    assert!(codex_needs_setup(&codex_unsigned));
    assert_eq!(
        codex_card_provider(&model.providers, Some("codex"), None),
        None
    );
    assert_eq!(
        codex_card_provider(&model.providers, Some("claudeAgent"), None)
            .map(|p| p.instance_id.as_str()),
        Some("claudeAgent")
    );
    assert!(welcome_offers_phone(true, true, true, &[]));
    assert!(!welcome_offers_phone(true, true, true, &["connect".into()]));
    assert!(!welcome_offers_phone(false, true, true, &[]));
}

#[test]
fn first_run_gate_rules_match_the_web() {
    assert!(is_first_run_workspace_provenance_authoritative(true, None));
    assert!(!is_first_run_workspace_provenance_authoritative(
        true,
        Some("pending")
    ));
    assert!(!is_first_run_workspace_provenance_authoritative(
        false,
        Some("complete")
    ));
    let mut state = FirstRunGateState::default();
    state = transition_first_run_gate_state(state, FirstRunEvent::Timeout);
    assert!(state.stalled);
    state =
        transition_first_run_gate_state(state, FirstRunEvent::Evidence(FirstRunDecision::Wizard));
    assert_eq!(
        state,
        FirstRunGateState {
            decision: FirstRunDecision::Wizard,
            stalled: false
        }
    );
    assert_eq!(
        transition_first_run_gate_state(state, FirstRunEvent::Evidence(FirstRunDecision::Pending)),
        state
    );
    let base = FirstRunDecisionInput {
        enabled: true,
        hydrated: true,
        completed: false,
        bootstrapped: true,
        authoritative: true,
        workspace_authoritative: true,
        workspace_provenance_authoritative: true,
        catalog_ready: true,
        server_config_available: true,
        workspace_fresh: true,
        project_count: 0,
        thread_count: 0,
    };
    assert_eq!(
        resolve_first_run_decision(&base),
        (FirstRunDecision::Wizard, false)
    );
    assert_eq!(
        resolve_first_run_decision(&FirstRunDecisionInput {
            completed: true,
            ..base.clone()
        }),
        (FirstRunDecision::App, false)
    );
    assert_eq!(
        resolve_first_run_decision(&FirstRunDecisionInput {
            hydrated: false,
            ..base.clone()
        }),
        (FirstRunDecision::Pending, false)
    );
    assert_eq!(
        resolve_first_run_decision(&FirstRunDecisionInput {
            workspace_fresh: false,
            ..base.clone()
        }),
        (FirstRunDecision::App, true)
    );
    assert_eq!(
        resolve_first_run_decision(&FirstRunDecisionInput {
            project_count: 2,
            ..base.clone()
        }),
        (FirstRunDecision::App, true)
    );
    assert_eq!(
        resolve_first_run_decision(&FirstRunDecisionInput {
            catalog_ready: false,
            ..base.clone()
        }),
        (FirstRunDecision::Pending, false)
    );
    assert_eq!(
        resolve_hosted_first_run_decision(false),
        (FirstRunDecision::Pending, false)
    );
    assert_eq!(
        resolve_hosted_first_run_decision(true),
        (FirstRunDecision::App, false)
    );
    assert!(is_fresh_first_run_workspace(
        None,
        None,
        None,
        false,
        &[],
        None,
        false,
        &[],
        None
    ));
    assert!(is_fresh_first_run_workspace(
        Some("env-local"),
        Some("/work"),
        Some("p1"),
        true,
        &[("env-local".into(), "/work".into(), "p1".into())],
        Some("t1"),
        true,
        &[("env-local".into(), "p1".into(), "t1".into(), false)],
        Some("p1")
    ));
    assert!(!is_fresh_first_run_workspace(
        Some("env-local"),
        Some("/other"),
        Some("p1"),
        true,
        &[("env-local".into(), "/work".into(), "p1".into())],
        None,
        false,
        &[],
        None
    ));
}

#[test]
fn welcome_model_actions_and_selection() {
    let mut model = WelcomeModel::recorded();
    assert_eq!(model.view_state(), WelcomeViewState::Ready);
    assert!(model.show_phone());
    assert_eq!(model.phone.connect_state(), "reachable");
    let (on_command, seen) = recording();
    assert_eq!(model.selected_candidates().len(), 1);
    assert_eq!(model.new_selected_count(), 1);
    assert_eq!(model.default_keys().len(), 1);
    model.review_open = true;
    model.toggle_candidate("[\"env-local\",\"/work/demo-app/packages/web\"]");
    assert_eq!(model.selected_candidates().len(), 2);
    model.select_all_candidates(false);
    assert_eq!(model.selected_candidates().len(), 0);
    assert_eq!(model.start(&on_command), ActionOutcome::Success);
    assert_eq!(
        seen.lock().unwrap().last().unwrap(),
        &WelcomeCommand::CompleteOnboarding
    );
    assert!(model.started);
    assert_eq!(
        model.turn_on_provider("grok", &on_command),
        ActionOutcome::Success
    );
    assert!(
        model
            .providers
            .iter()
            .find(|provider| provider.instance_id == "grok")
            .unwrap()
            .enabled
    );
    let before = seen.lock().unwrap().len();
    assert_eq!(
        model.run_provider_action("claudeAgent", &on_command),
        ActionOutcome::Success
    );
    match seen.lock().unwrap().last().unwrap() {
        WelcomeCommand::OpenTerminal {
            instance_id,
            command,
            ..
        } => {
            assert_eq!(instance_id, "claudeAgent");
            assert!(command.contains("claude.ai/install"));
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(
        model.run_provider_action("codex", &on_command),
        ActionOutcome::Success
    );
    assert_eq!(
        model.run_provider_action("pi", &on_command),
        ActionOutcome::Success
    );
    assert_eq!(seen.lock().unwrap().len(), before + 3);
    let mut scan_model = WelcomeModel::from_fixture(&json!({
        "environmentId": "env-local", "environmentLabel": "Studio machine",
        "historyImportAllowed": true, "historyImportEnabled": false,
        "scan": { "isPending": false, "error": null, "truncated": false, "data": null },
        "providers": [], "projects": [], "gate": { "enabled": true, "hydrated": true, "completed": true }
    }));
    assert_eq!(scan_model.view_state(), WelcomeViewState::Empty);
    assert_eq!(
        scan_model.enable_history_import(&on_command),
        ActionOutcome::Success
    );
    assert!(scan_model.history_import_enabled);
    assert!(scan_model.scan.pending);
    assert_eq!(
        scan_model.enable_history_import(&on_command),
        ActionOutcome::Success
    );
}

#[test]
fn states_cover_loading_empty_failed_no_permission_disconnected_and_recovery() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let make = |patch: Value| {
        let mut fixture = value.clone();
        for (key, value) in patch.as_object().unwrap() {
            fixture[key] = value.clone();
        }
        WelcomeModel::from_fixture(&fixture).view_state()
    };
    assert_eq!(
        make(json!({ "gate": { "enabled": true, "hydrated": true, "completed": false } })),
        WelcomeViewState::Loading
    );
    assert_eq!(
        make(
            json!({ "gate": { "enabled": true, "hydrated": true, "completed": false, "stalled": true, "authoritative": false } })
        ),
        WelcomeViewState::RecoveryConnection
    );
    assert_eq!(
        make(json!({ "gate": { "enabled": true, "hydrated": true, "settingsReadFailed": true } })),
        WelcomeViewState::RecoverySettings
    );
    assert_eq!(
        make(
            json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "providers": [], "scan": { "isPending": false, "error": null, "data": null } })
        ),
        WelcomeViewState::Empty
    );
    assert_eq!(
        make(
            json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "providers": [], "scan": { "isPending": false, "error": "offline", "data": null } })
        ),
        WelcomeViewState::Failed
    );
    assert_eq!(
        make(
            json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "canOperateTerminal": false, "canManageProviders": false, "canWriteImport": false })
        ),
        WelcomeViewState::NoPermission
    );
    assert_eq!(
        make(
            json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "providers": [{ "instanceId": "grok", "driver": "grok", "name": "Grok Build", "enabled": false, "installed": false, "status": "disabled", "authStatus": "unknown" }], "scan": { "isPending": false, "error": null, "data": { "candidates": [] } }, "phone": { "signedIn": false } })
        ),
        WelcomeViewState::Disconnected
    );
}

#[test]
fn fixture_has_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden));
    }
}

#[test]
fn copy_exists_in_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/onboarding/WelcomePage.tsx",
        "apps/web/src/components/onboarding/FirstRunGate.tsx",
        "apps/web/src/onboarding/projectImport.logic.ts",
        "apps/web/src/onboarding/providerReadiness.logic.ts",
        "apps/web/src/onboarding/welcomePage.logic.ts",
        "apps/web/src/onboarding/firstRun.logic.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources)
        .replace("<Var>", "")
        .replace("</Var>", "")
        .replace("{importSourcesLabel}", "{sources}");
    for text in [
        copy::WELCOME_TO_ORTES,
        copy::WELCOME,
        copy::AGENTS,
        copy::PROJECTS,
        copy::PHONE,
        copy::CHECKING_LABEL,
        copy::CHECKING,
        copy::SET_UP_ONE_AGENT,
        copy::START_WITHOUT_AGENT,
        copy::START,
        copy::STARTING,
        copy::IMPORTING,
        copy::IMPORT_THREADS_AND_START,
        copy::ADD_MORE_AGENTS,
        copy::SET_UP_AN_AGENT,
        copy::TURN_ON,
        copy::SET_UP,
        copy::SIGN_IN,
        copy::DETAILS,
        copy::UPDATE,
        copy::INSTALL,
        copy::INSTALL_AGENT,
        copy::NOT_INSTALLED,
        copy::SET_UP_AGENT,
        copy::TURN_ON_AGENT,
        copy::ACTION_AGENT,
        copy::COULD_NOT_TURN_ON,
        copy::COULD_NOT_OPEN_TERMINAL,
        copy::CANNOT_CONTROL_TERMINALS,
        copy::CANNOT_MANAGE_AGENTS,
        copy::MORE_AGENTS_ACP,
        copy::BROWSE,
        copy::USE_LOCAL_MODEL,
        copy::RUN_MODELS,
        copy::PREPARING_COMMAND,
        copy::REVIEW_COMMAND,
        copy::CLOSE,
        copy::COULD_NOT_SAVE_CODEX,
        copy::HISTORY_IMPORT_OFF,
        copy::HISTORY_IMPORT_PROMPT,
        copy::SCAN_THIS_COMPUTER,
        copy::OPEN_SETTINGS,
        copy::LOOKING_FOR_PROJECTS,
        copy::FROM_HISTORY,
        copy::IMPORT_PROJECTS,
        copy::IMPORT_COUNT_PROJECTS,
        copy::IMPORT_ONE_PROJECT,
        copy::REVIEW_ALL,
        copy::HIDE,
        copy::SELECT_ALL,
        copy::SELECT_NONE,
        copy::SELECTED_OF_TOTAL,
        copy::OTHER_FOLDERS,
        copy::COULD_NOT_CHECK_PROJECTS,
        copy::COULD_NOT_CHECK_AGAIN,
        copy::RETRY,
        copy::SCAN_LIMIT,
        copy::IMPORT_PERMISSION,
        copy::IMPORT_HISTORY_FAILED,
        copy::IMPORTED_THREADS,
        copy::IMPORTED_THREADS_SOME_MISSING,
        copy::THREADS_NOT_IMPORTED,
        copy::SOME_HISTORY_NOT_IMPORTED,
        copy::COULD_NOT_FINISH,
        copy::SETTINGS_NOT_SAVED,
        copy::FINISHING_SETUP,
        copy::ONE_MOMENT,
        copy::IMPORT_PROJECT_AND_START,
        copy::IMPORT_PROJECTS_AND_START,
        copy::USE_PHONE,
        copy::SCAN_PHONE,
        copy::PHONE_APP_TITLE,
        copy::CHECKING_CONNECT,
        copy::COULD_NOT_CHECK_CONNECT,
        copy::CHECK_ORTES_CONNECT,
        copy::PHONE_REACHABLE,
        copy::CONNECT_ON,
        copy::CONNECT_UNREACHABLE,
        copy::SIGNED_IN_SHARE,
        copy::SET_UP_CONNECT,
        copy::SIGN_IN_CONNECT,
        copy::RETRY_SIGN_IN,
        copy::SIGN_IN_TO_CONNECT,
        copy::COULD_NOT_READ_SETTINGS,
        copy::STILL_CONNECTING,
        copy::SETTINGS_COULD_NOT_LOAD,
        copy::CANNOT_CONFIRM_WORKSPACE,
        copy::RELOAD,
    ] {
        assert!(sources.contains(&squash(text)), "missing copy: {text}");
    }
    assert!(sources.contains("Settingup"));
}

#[gpui_kit::test]
fn renders_light_dark_and_all_states(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut models = vec![WelcomeModel::recorded()];
    for patch in [
        json!({ "gate": { "enabled": true, "hydrated": true, "completed": false } }),
        json!({ "gate": { "enabled": true, "hydrated": true, "settingsReadFailed": true } }),
        json!({ "gate": { "enabled": true, "hydrated": true, "completed": false, "stalled": true, "authoritative": false } }),
        json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "providers": [], "scan": { "isPending": false, "error": "offline", "data": null } }),
        json!({ "gate": { "enabled": true, "hydrated": true, "completed": true }, "canOperateTerminal": false, "canManageProviders": false, "canWriteImport": false }),
    ] {
        let mut fixture = value.clone();
        for (key, value) in patch.as_object().unwrap() {
            fixture[key] = value.clone();
        }
        models.push(WelcomeModel::from_fixture(&fixture));
    }
    for model in models {
        for theme in [Theme::light(), Theme::dark()] {
            let on_command: OnWelcomeCommand = Arc::new(|_| ActionOutcome::Success);
            let opening = cx.update(|cx| open_screen(cx, theme, model.clone(), on_command));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("renders");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
