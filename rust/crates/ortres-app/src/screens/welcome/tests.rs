use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::view::{Selection, default_keys, selected, turned_on_instance};
use super::*;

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
    let provider = |id: &str, status: &str, auth: &str, installed: bool| ProviderInfo {
        instance_id: id.into(),
        driver: id.into(),
        name: id.into(),
        enabled: true,
        installed,
        status: status.into(),
        auth_status: auth.into(),
        compatibility: None,
    };
    let codex = provider("codex", "ready", "authenticated", true);
    let pi = provider("pi", "warning", "unauthenticated", true);
    let grok = provider("grok", "warning", "unauthenticated", false);
    let claude = provider("claudeAgent", "warning", "unknown", false);
    let agents = group_welcome_agents(&[pi, grok, codex.clone(), claude]);
    assert_eq!(agents.ready_count, 1);
    let found: Vec<_> = agents
        .found
        .iter()
        .map(|it| it.instance_id.as_str())
        .collect();
    assert_eq!(found, ["codex", "pi"]);
    assert_eq!(agents.available.len(), 2);
    assert!(agents.checking, "Claude Code is still being checked");
    assert!(!codex_needs_setup(&codex));
    assert!(codex_needs_setup(&provider(
        "codex",
        "warning",
        "unauthenticated",
        true
    )));
    let broken = ProviderInfo {
        compatibility: Some("broken".into()),
        ..codex
    };
    assert!(is_broken_version(&broken));
    assert_eq!(welcome_agent_state(&broken), ProviderState::Attention);
}

#[test]
fn first_run_gate_rules_match_the_web() {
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
fn start_takes_the_recent_new_projects_until_the_person_picks() {
    let now = parse_iso_ms("2026-12-30T12:00:00Z").unwrap();
    let candidates = [
        candidate("/work/recent", 3, "2026-12-29T10:00:00Z"),
        candidate("/work/old", 5, "2026-10-01T09:00:00Z"),
    ];
    let keys = |picked: Vec<&Candidate>| -> Vec<String> {
        picked.into_iter().map(|it| it.path.clone()).collect()
    };
    assert_eq!(
        keys(selected(&candidates, &[], None, now)),
        ["/work/recent"]
    );
    assert_eq!(default_keys(&candidates, &[], now).len(), 1);
    let none = Selection {
        known: candidates.iter().map(Candidate::key).collect(),
        keys: std::collections::BTreeSet::new(),
    };
    assert!(selected(&candidates, &[], Some(&none), now).is_empty());
    let taken = [(
        "env-local".to_owned(),
        "/work/recent".to_owned(),
        "p1".to_owned(),
    )];
    assert!(selected(&candidates, &taken, None, now).is_empty());
    assert_eq!(default_keys(&candidates, &taken, now).len(), 1);
}

#[test]
fn turning_an_agent_on_clears_both_switches() {
    let stored = json!({ "driver": "codex", "enabled": false, "config": { "enabled": false } });
    let on = turned_on_instance(&stored);
    assert_eq!(on["enabled"], true);
    assert_eq!(on["config"]["enabled"], true);
    let plain = turned_on_instance(&json!({ "driver": "pi" }));
    assert_eq!(plain, json!({ "driver": "pi", "enabled": true }));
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
        copy::THIS_COMPUTER,
        copy::AGENTS,
        copy::PROJECTS,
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
        copy::NOT_INSTALLED,
        copy::COULD_NOT_TURN_ON,
        copy::CANNOT_MANAGE_AGENTS,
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
        copy::RETRY,
        copy::SCAN_LIMIT,
        copy::IMPORT_PERMISSION,
        copy::IMPORT_HISTORY_FAILED,
        copy::IMPORTED_THREADS,
        copy::THREADS_NOT_IMPORTED,
        copy::SOME_HISTORY_NOT_IMPORTED,
        copy::COULD_NOT_FINISH,
        copy::SETTINGS_NOT_SAVED,
        copy::IMPORT_PROJECT_AND_START,
        copy::IMPORT_PROJECTS_AND_START,
        copy::STILL_CONNECTING,
    ] {
        assert!(sources.contains(&squash(text)), "missing copy: {text}");
    }
    assert!(sources.contains("Settingup"));
}

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match std::future::Future::poll(
        task.as_mut(),
        &mut std::task::Context::from_waker(std::task::Waker::noop()),
    ) {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the window should be open"),
    }
}

#[gpui_kit::test]
fn renders_the_recorded_pictures(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for picture in [Picture::Start, Picture::Review] {
        for theme in [crate::theme::Theme::light(), crate::theme::Theme::dark()] {
            let opening = cx.update(|cx| {
                crate::theme::apply_to_gpui_kit(&theme, cx);
                cx.open_window(WindowOptions::default(), move |window, cx| {
                    let view = recorded(picture, window, cx);
                    cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
                })
            });
            cx.run_until_parked();
            let window: AnyWindowHandle = ready(opening).expect("the welcome window opens").into();
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("renders");
            cx.run_until_parked();
        }
    }
}

#[test]
fn a_new_install_offers_every_agent_under_the_webs_names() {
    let data: serde_json::Value = serde_json::from_str(include_str!("first.json")).unwrap();
    let providers: Vec<ProviderInfo> = data["config"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(super::view::provider_info)
        .collect();
    let agents = group_welcome_agents(&providers);
    assert!(!agents.checking);
    assert!(agents.found.is_empty());
    assert_eq!(agents.ready_count, 0);
    let names: Vec<&str> = agents.available.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Antigravity",
            "Claude",
            "Codex",
            "Cursor",
            "fx",
            "Grok",
            "Kiro",
            "Muse Code",
            "NoName",
            "OMP",
            "OpenCode",
            "Pi"
        ]
    );
}

#[test]
fn an_agent_found_on_the_computer_is_listed_apart() {
    let found = serde_json::json!({
        "instanceId": "codex", "driver": "codex", "enabled": true, "installed": true,
        "status": "ready", "auth": { "status": "authenticated" }
    });
    let provider = super::view::provider_info(&found).unwrap();
    let agents = group_welcome_agents(&[provider]);
    assert_eq!((agents.found.len(), agents.ready_count), (1, 1));
}

#[test]
fn the_words_of_the_first_start_are_the_webs() {
    assert_eq!(
        strings::LOCAL_MODELS_LEAD,
        "Run models on your own hardware. Cloud agents remain available."
    );
    assert_eq!(strings::USE_LOCAL_MODEL, "Use a local model");
    assert_eq!(strings::MORE_IN_REGISTRY, "More agents in the ACP Registry");
    assert_eq!(strings::BROWSE, "Browse");
}
