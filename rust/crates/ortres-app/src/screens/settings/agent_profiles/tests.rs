use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<AgentProfileAction>>>, OnAction) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&actions);
    let on_action: OnAction = Arc::new(move |action| sink.lock().unwrap().push(action));
    (actions, on_action)
}

fn profile(name: &str, archived: bool) -> AgentProfile {
    AgentProfile {
        id: name.to_lowercase(),
        name: name.to_owned(),
        icon: None,
        description: None,
        instructions: "Be brief.".to_owned(),
        instructions_visible: true,
        instructions_length: 9,
        runtime_mode: None,
        interaction_mode: None,
        model_selection: None,
        accent_color: None,
        archived_at: archived.then(|| "2026-02-01T00:00:00.000Z".to_owned()),
        revision: "r1".to_owned(),
    }
}

#[test]
fn requires_a_name_and_bounds_instructions() {
    assert_eq!(
        agent_profile_draft_problem(&EMPTY_AGENT_PROFILE_DRAFT),
        Some(AgentProfileDraftProblem::NameRequired)
    );
    assert_eq!(
        agent_profile_draft_problem(&AgentProfileDraft {
            name: "  Rev ".to_owned(),
            ..EMPTY_AGENT_PROFILE_DRAFT.clone()
        }),
        None
    );
    assert_eq!(
        agent_profile_draft_problem(&AgentProfileDraft {
            name: "Rev".to_owned(),
            instructions: "x".repeat(16_001),
            ..EMPTY_AGENT_PROFILE_DRAFT.clone()
        }),
        Some(AgentProfileDraftProblem::InstructionsTooLong)
    );
}

#[test]
fn draft_fields_trim_omit_empty_and_keep_the_stored_model_and_accent_color() {
    let fields = draft_to_fields(&AgentProfileDraft {
        name: " Rev ".to_owned(),
        description: " ".to_owned(),
        ..EMPTY_AGENT_PROFILE_DRAFT.clone()
    });
    assert_eq!(fields.name, "Rev");
    assert_eq!(fields.description, None);
    assert_eq!(fields.icon, None);
    assert_eq!(fields.instructions, "");
    let stored = AgentProfile {
        accent_color: Some("#fff".to_owned()),
        model_selection: Some(json!({ "model": "gpt", "instanceId": "codex" })),
        runtime_mode: Some("auto".to_owned()),
        ..profile("Rev", false)
    };
    let mut draft = profile_to_draft(&stored);
    draft.runtime_mode = "auto".to_owned();
    let fields = draft_to_fields(&draft);
    assert_eq!(
        fields.to_input()["modelSelection"],
        json!({ "model": "gpt", "instanceId": "codex" })
    );
    assert_eq!(fields.accent_color.as_deref(), Some("#fff"));
    assert_eq!(fields.runtime_mode.as_deref(), Some("auto"));
    assert_eq!(
        draft_to_fields(&AgentProfileDraft {
            icon: "  🔍  ".to_owned(),
            name: "n".to_owned(),
            ..EMPTY_AGENT_PROFILE_DRAFT.clone()
        })
        .icon
        .as_deref(),
        Some("🔍")
    );
}

#[test]
fn splits_active_from_archived_sorted_by_name() {
    let (active, archived) = split_agent_profiles(&[
        profile("b", false),
        profile("a", true),
        profile("A2", false),
    ]);
    let active_names: Vec<&str> = active.iter().map(|entry| entry.name.as_str()).collect();
    let archived_names: Vec<&str> = archived.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(active_names, vec!["A2", "b"]);
    assert_eq!(archived_names, vec!["a"]);
}

#[test]
fn recorded_fixture_is_sanitized_and_has_profiles_and_issues() {
    let model = AgentProfilesModel::recorded();
    assert_eq!(model.access, AccessState::Ready);
    assert_eq!(model.environments.len(), 1);
    let environment = &model.environments[0];
    assert!(environment.connected && environment.can_manage);
    let EnvironmentLoad::Loaded {
        directory,
        profiles,
        issues,
    } = &environment.load
    else {
        panic!("loaded profiles");
    };
    assert_eq!(directory, "userdata/agent-profiles");
    assert_eq!(profiles.len(), 2);
    assert_eq!(issues.len(), 1);
    assert_eq!(issue_reason_label(&issues[0].reason), copy::ISSUE_INVALID);
    let fixture = include_str!("fixture.json");
    for secret in [
        "/home/", "/Users/", "C:\\", "token", "secret", "password", "Bearer",
    ] {
        assert!(!fixture.contains(secret), "fixture contains {secret}");
    }
}

#[test]
fn loading_failed_empty_no_permission_and_disconnected_states_are_representable() {
    assert_eq!(
        AgentProfilesModel::loading().environments[0].load,
        EnvironmentLoad::Loading
    );
    let failed = AgentProfilesModel::failed("The server did not answer.");
    assert_eq!(
        failed.environments[0].load,
        EnvironmentLoad::Failed("The server did not answer.".to_owned())
    );
    assert!(
        AgentProfilesModel::no_environments()
            .environments
            .is_empty()
    );
    let mut denied = AgentProfilesModel::recorded();
    denied.environments[0].can_manage = false;
    assert!(!denied.can_create());
    let mut offline = AgentProfilesModel::recorded();
    offline.environments[0].connected = false;
    assert!(!offline.can_create());
    let disconnected = AgentProfilesModel::from_fixture(&json!({ "access": "disconnected" }));
    assert!(!disconnected.can_create());
    let checking = AgentProfilesModel::from_fixture(&json!({ "access": "checking" }));
    assert_eq!(checking.access, AccessState::Checking);
    let denied_access = AgentProfilesModel::from_fixture(&json!({
        "access": "denied",
        "accessError": "This connection needs permission to view and manage Ortres Connect settings."
    }));
    assert!(!denied_access.can_create());
}

#[test]
fn actions_go_through_the_central_callback_and_respect_permissions_and_busy() {
    let (actions, on_action) = sink();
    let mut model = AgentProfilesModel::recorded();
    model.open_editor("local", None, &on_action);
    assert_eq!(
        model.editor,
        Some(DraftLocation {
            environment_id: "local".to_owned(),
            profile_id: None
        })
    );
    model.patch_draft(|draft| {
        draft.name = " Review ".to_owned();
        draft.description = " Checks ".to_owned();
        draft.runtime_mode = "plan".to_owned();
    });
    model.submit(&on_action);
    assert!(model.saving);
    assert_eq!(
        actions.lock().unwrap()[1],
        AgentProfileAction::Create {
            environment_id: "local".to_owned(),
            fields: AgentProfileFields {
                name: "Review".to_owned(),
                icon: None,
                accent_color: None,
                description: Some("Checks".to_owned()),
                instructions: String::new(),
                model_selection: None,
                runtime_mode: Some("plan".to_owned()),
                interaction_mode: None,
            },
        }
    );
    model.finish_save(Ok(()));
    assert!(!model.saving);
    assert!(model.editor.is_none());

    let stored = model.environments[0].clone();
    let EnvironmentLoad::Loaded { profiles, .. } = &stored.load else {
        panic!("loaded");
    };
    let first = profiles[0].clone();
    model.open_editor("local", Some(&first), &on_action);
    model.patch_draft(|draft| {
        draft.name = "Renamed".to_owned();
    });
    model.submit(&on_action);
    assert!(matches!(
        actions.lock().unwrap().last(),
        Some(AgentProfileAction::Update {
            id,
            expected_revision,
            ..
        }) if id.as_str() == "reviewer" && expected_revision.as_str() == "r1"
    ));
    model.finish_save(Err("The file is not a valid profile.".to_owned()));
    assert_eq!(
        model.editor_error.as_deref(),
        Some("The file is not a valid profile.")
    );
    model.set_saving(false);
    model.close_editor(&on_action);

    model.set_archived("local", &first, true, &on_action);
    assert!(model.action_busy("reviewer"));
    assert!(matches!(
        actions.lock().unwrap().last(),
        Some(AgentProfileAction::SetArchived { archived: true, .. })
    ));
    model.clear_archive_result("reviewer");
    model.request_delete("local", "reviewer", "Reviewer", false, &on_action);
    assert!(model.confirm_delete.is_some());
    model.confirm_delete(&on_action);
    assert!(model.confirm_delete.is_none());
    assert!(matches!(
        actions.lock().unwrap().last(),
        Some(AgentProfileAction::Delete { id, .. }) if id.as_str() == "reviewer"
    ));
    model.clear_archive_result("reviewer");

    model.environments[0].can_manage = false;
    let before = actions.lock().unwrap().len();
    model.open_editor("local", Some(&first), &on_action);
    model.set_archived("local", &first, false, &on_action);
    model.request_delete("local", "reviewer", "Reviewer", false, &on_action);
    assert_eq!(actions.lock().unwrap().len(), before);
}

#[test]
fn runtime_and_interaction_labels_come_from_the_web_config() {
    assert_eq!(
        runtime_mode_label("approval-required"),
        copy::RUNTIME_SUPERVISED
    );
    assert_eq!(
        runtime_mode_label("auto-accept-edits"),
        copy::RUNTIME_AUTO_ACCEPT_EDITS
    );
    assert_eq!(runtime_mode_label("auto"), copy::RUNTIME_AUTO);
    assert_eq!(runtime_mode_label("full-access"), copy::RUNTIME_FULL_ACCESS);
    assert_eq!(interaction_mode_label("default"), copy::DEFAULT_INTERACTION);
    assert_eq!(interaction_mode_label("plan"), copy::PLAN_INTERACTION);
    assert_eq!(RUNTIME_MODE_OPTIONS.len(), 4);
}

#[test]
fn every_used_string_exists_in_the_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/AgentProfilesSettings.tsx",
        "apps/web/src/components/settings/agentProfilesSettings.logic.ts",
        "apps/web/src/components/chat/runtimeModeConfig.ts",
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
        "apps/web/src/components/settings/SettingsScopeSentence.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/ConnectionsSettings.tsx",
        "apps/web/src/components/settings/BrowserImportWizard.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::AGENT_PROFILES,
        copy::NEW_PROFILE,
        copy::NO_ENVIRONMENTS,
        copy::CONNECT_ENVIRONMENT,
        copy::INSTRUCTIONS_NOTE,
        copy::ENVIRONMENT_DISCONNECTED,
        copy::RECONNECT_LABEL,
        copy::COULD_NOT_LOAD,
        copy::LOADING,
        copy::NO_PROFILES,
        copy::NO_PROFILES_DESCRIPTION,
        copy::ARCHIVED,
        copy::ARCHIVED_COUNT,
        copy::INSTRUCTIONS_HIDDEN,
        copy::ACTIONS_FOR,
        copy::EDIT,
        copy::ARCHIVE,
        copy::RESTORE,
        copy::DELETE,
        copy::STORED_AS_FILES,
        copy::FILES_USED,
        copy::DELETE_CONFIRM,
        copy::DELETE_IRREVERSIBLE,
        copy::COULD_NOT_ARCHIVE,
        copy::COULD_NOT_RESTORE,
        copy::COULD_NOT_DELETE,
        copy::EDIT_PROFILE,
        copy::NEW_PROFILE_TITLE,
        copy::EDITOR_DESCRIPTION,
        copy::ICON,
        copy::NAME,
        copy::NAME_PLACEHOLDER,
        copy::DESCRIPTION,
        copy::INSTRUCTIONS,
        copy::INSTRUCTIONS_PLACEHOLDER,
        copy::RUNTIME_MODE,
        copy::INTERACTION_MODE,
        copy::USE_COMPOSER_CHOICE,
        copy::CANCEL,
        copy::SAVE_PROFILE,
        copy::CREATE_PROFILE,
        copy::DEFAULT_INTERACTION,
        copy::PLAN_INTERACTION,
        copy::RUNTIME_SUPERVISED,
        copy::RUNTIME_AUTO_ACCEPT_EDITS,
        copy::RUNTIME_AUTO,
        copy::RUNTIME_FULL_ACCESS,
        copy::ISSUE_UNREADABLE,
        copy::ISSUE_TOO_LARGE,
        copy::ISSUE_INVALID,
        copy::ISSUE_RETIRED_ID,
        copy::CONNECT_DISCONNECTED,
        copy::CHECKING_ACCESS,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn the_status_line_names_the_model_and_hidden_instructions() {
    let mut profile = AgentProfilesModel::recorded()
        .environments
        .iter()
        .find_map(|environment| match &environment.load {
            EnvironmentLoad::Loaded { profiles, .. } => profiles.first().cloned(),
            _ => None,
        })
        .unwrap();
    profile.model_selection = Some(json!({ "model": "model-a", "instanceId": "codex" }));
    profile.instructions_visible = false;
    assert_eq!(
        view::status_words(&profile),
        "model-a · Instructions hidden"
    );
    profile.model_selection = None;
    profile.instructions_visible = true;
    assert_eq!(view::status_words(&profile), "");
}

#[gpui_kit::test]
fn renders_loading_empty_failed_no_access_and_editor_states_in_light_and_dark(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let mut editor = AgentProfilesModel::recorded();
    let (_, noop) = sink();
    editor.draft.name = "Reviewer".to_owned();
    editor.editor = Some(DraftLocation {
        environment_id: "local".to_owned(),
        profile_id: None,
    });
    let mut confirm = AgentProfilesModel::recorded();
    confirm.confirm_delete = Some(DeleteTarget {
        environment_id: "local".to_owned(),
        id: "reviewer".to_owned(),
        name: "Reviewer".to_owned(),
        issue: false,
    });
    let mut offline = AgentProfilesModel::recorded();
    offline.environments[0].connected = false;
    let models = [
        ("recorded", AgentProfilesModel::recorded()),
        ("editor", editor),
        ("confirm", confirm),
        ("offline", offline),
        ("loading", AgentProfilesModel::loading()),
        ("empty", AgentProfilesModel::no_environments()),
        (
            "failed",
            AgentProfilesModel::failed("The server did not answer."),
        ),
        (
            "disconnected",
            AgentProfilesModel::from_fixture(&json!({ "access": "disconnected" })),
        ),
        (
            "denied",
            AgentProfilesModel::from_fixture(&json!({
                "access": "denied",
                "accessError": "This connection needs permission to view and manage Ortres Connect settings."
            })),
        ),
    ];
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        for (_, model) in &models {
            let opening =
                cx.update(|cx| open_screen(cx, theme.clone(), model.clone(), Arc::clone(&noop)));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the profiles screen opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the profiles screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn fields_hold_no_more_than_the_web_allows() {
    assert!(fits("abcd", 4));
    assert!(!fits("abcde", 4));
    assert!(!fits("🤖🤖🤖", 4), "an emoji counts twice");
}

#[test]
fn the_server_decides_what_the_page_shows() {
    let loading = AgentProfilesModel::from_server(&ServerState::Ready, "Box", true, None, None);
    assert_eq!(loading.environments[0].load, EnvironmentLoad::Loading);
    let failed = AgentProfilesModel::from_server(
        &ServerState::Ready,
        "Box",
        true,
        None,
        Some("no".to_owned()),
    );
    assert_eq!(
        failed.environments[0].load,
        EnvironmentLoad::Failed("no".to_owned())
    );
    let listed = json!({ "profiles": [], "issues": [], "directory": "profiles" });
    let mut model =
        AgentProfilesModel::from_server(&ServerState::Ready, "Box", false, Some(&listed), None);
    assert!(!model.can_create());
    assert!(!model.follow(model.clone()));
}
