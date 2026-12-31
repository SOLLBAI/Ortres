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

fn sink() -> (Arc<Mutex<Vec<SecretAction>>>, OnAction) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&actions);
    let on_action: OnAction = Arc::new(move |action| sink.lock().unwrap().push(action));
    (actions, on_action)
}

fn session(scopes: &[&str]) -> SessionGrant {
    SessionGrant {
        authenticated: true,
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        permissions: None,
        server_update_scope: None,
    }
}

fn one_password_source(id: &str) -> SecretSource {
    SecretSource {
        id: id.to_owned(),
        kind: ONE_PASSWORD_KIND.to_owned(),
        label: "Personal".to_owned(),
    }
}

#[test]
fn classifies_and_drafts_secret_providers_like_the_web() {
    let provider = SecretProviderConfig::one_password("Personal", "my.1password.com");
    assert_eq!(
        classify_secret_provider(&provider),
        ClassifiedSecretProvider::OnePassword {
            account: "my.1password.com".to_owned()
        }
    );
    assert_eq!(
        draft_from_secret_provider(&provider),
        SecretProviderDraft {
            name: "Personal".to_owned(),
            account: "my.1password.com".to_owned()
        }
    );
    let unsupported = SecretProviderConfig {
        kind: "vault_legacy".to_owned(),
        label: "Legacy".to_owned(),
        config: json!({ "account": "legacy" }),
    };
    assert_eq!(
        classify_secret_provider(&unsupported),
        ClassifiedSecretProvider::Unsupported
    );
    assert_eq!(draft_from_secret_provider(&unsupported).account, "");
    for bad_account in ["--help", "has space", "", "a/b", "中文"] {
        let bad = SecretProviderConfig {
            kind: ONE_PASSWORD_KIND.to_owned(),
            label: "Bad".to_owned(),
            config: json!({ "account": bad_account }),
        };
        assert_eq!(
            classify_secret_provider(&bad),
            ClassifiedSecretProvider::Unsupported,
            "{bad_account}"
        );
    }
    let bad_kind = SecretProviderConfig {
        kind: ONE_PASSWORD_KIND.to_owned(),
        label: "Bad".to_owned(),
        config: json!({ "account": 42 }),
    };
    assert_eq!(
        classify_secret_provider(&bad_kind),
        ClassifiedSecretProvider::Unsupported
    );
    assert_eq!(
        secret_provider_id_from_name("  1Password!  "),
        Some("1password".to_owned())
    );
    assert_eq!(
        secret_provider_id_from_name("Personal (team)"),
        Some("personal-team".to_owned())
    );
    assert_eq!(secret_provider_id_from_name("!!!"), None);
    assert_eq!(
        secret_provider_id_from_name("--help"),
        Some("help".to_owned())
    );
}

#[test]
fn secret_provider_from_draft_matches_web_cases() {
    let empty = HashSet::new();
    let (id, config) = secret_provider_from_draft(
        &SecretProviderDraft {
            name: "  1Password!  ".to_owned(),
            account: "my.1password.com".to_owned(),
        },
        &empty,
        &SecretProviderTarget::Add,
    )
    .expect("valid add");
    assert_eq!(id, "1password");
    assert_eq!(config.kind, ONE_PASSWORD_KIND);
    assert_eq!(config.label, "1Password!");
    assert_eq!(config.config, json!({ "account": "my.1password.com" }));

    let existing = HashSet::from(["1password".to_owned()]);
    let issues = secret_provider_from_draft(
        &SecretProviderDraft {
            name: "1Password".to_owned(),
            account: "--help".to_owned(),
        },
        &existing,
        &SecretProviderTarget::Add,
    )
    .expect_err("blocked draft");
    assert_eq!(issues.name.as_deref(), Some(copy::NAME_EXISTS));
    assert_eq!(issues.account.as_deref(), Some(copy::ACCOUNT_INVALID));

    let (id, config) = secret_provider_from_draft(
        &SecretProviderDraft {
            name: "Personal (team)".to_owned(),
            account: "team.1password.com".to_owned(),
        },
        &existing,
        &SecretProviderTarget::Edit("personal".to_owned()),
    )
    .expect("valid edit");
    assert_eq!(id, "personal");
    assert_eq!(config.label, "Personal (team)");
    assert_eq!(config.config, json!({ "account": "team.1password.com" }));

    let issues = secret_provider_from_draft(
        &SecretProviderDraft::empty(),
        &empty,
        &SecretProviderTarget::Add,
    )
    .expect_err("empty draft");
    assert_eq!(issues.name.as_deref(), Some(copy::NAME_REQUIRED));
    assert_eq!(issues.account.as_deref(), Some(copy::ACCOUNT_REQUIRED));

    let issues = secret_provider_from_draft(
        &SecretProviderDraft {
            name: "!!!".to_owned(),
            account: "my.1password.com".to_owned(),
        },
        &empty,
        &SecretProviderTarget::Add,
    )
    .expect_err("no letter or digit");
    assert_eq!(issues.name.as_deref(), Some(copy::NAME_NEEDS_ALNUM));
    assert_eq!(issues.account, None);
}

#[test]
fn secret_provider_uses_follow_the_web_settings_order() {
    let model = SecretsModel::recorded();
    let environment = model.environment().expect("recorded environment");
    let labels = |provider: &str| -> Vec<String> {
        secret_provider_uses(&environment.settings, provider)
            .into_iter()
            .map(|usage| usage.label)
            .collect()
    };
    assert_eq!(
        labels("personal"),
        [
            "Antigravity Work · API_TOKEN",
            "Codex · CODEX_TOKEN",
            "GitHub · github.com",
            "https://hub.test · Management Key",
            "Expo Simulators · Access Token",
            "Simlock Pool · Agent Token",
            "Voice · OpenAI",
        ]
        .map(str::to_owned)
        .to_vec()
    );
    assert_eq!(
        labels("work"),
        [
            "Antigravity Work · OTHER_TOKEN",
            "GitHub · ghe.example.test"
        ]
        .map(str::to_owned)
        .to_vec()
    );
    assert_eq!(labels("unused"), Vec::<String>::new());
    let personal = secret_provider_uses(&environment.settings, "personal");
    assert_eq!(personal[0].id, "provider:antigravity_work:env:API_TOKEN");
    assert_eq!(personal[1].id, "provider:codex_plain:env:CODEX_TOKEN");
    assert_eq!(personal[2].id, "source-control:github:tokens:github.com");
    assert_eq!(personal[6].id, "voice:openai");
    assert_eq!(titleize_field_key("managementKey"), "Management Key");
    assert_eq!(titleize_field_key("accessToken"), "Access Token");
    assert_eq!(titleize_field_key("agentToken"), "Agent Token");
    assert_eq!(titleize_field_key("api_key"), "Api key");
}

#[test]
fn provider_access_follows_the_web_grant_rules() {
    let mut legacy = session(&[ORCHESTRATION_OPERATE_SCOPE]);
    legacy.server_update_scope = Some("environment:maintain".to_owned());
    assert_eq!(
        resolve_remote_operate_access(Some(&legacy), false, false),
        OperateAccess::Denied
    );
    let legacy_without_auth = session(&[ORCHESTRATION_OPERATE_SCOPE]);
    assert_eq!(
        resolve_remote_operate_access(Some(&legacy_without_auth), false, false),
        OperateAccess::Granted
    );
    assert_eq!(
        resolve_remote_operate_access(Some(&session(&[PROVIDERS_MANAGE_SCOPE])), false, false),
        OperateAccess::Granted
    );
    assert_eq!(
        resolve_remote_operate_access(Some(&session(&["orchestration:read"])), false, false),
        OperateAccess::Denied
    );
    let mut unauthenticated = session(&[PROVIDERS_MANAGE_SCOPE]);
    unauthenticated.authenticated = false;
    assert_eq!(
        resolve_remote_operate_access(Some(&unauthenticated), false, false),
        OperateAccess::Denied
    );
    let mut permissions = session(&[PROVIDERS_MANAGE_SCOPE]);
    permissions.permissions = Some(vec!["orchestration:operate".to_owned()]);
    assert_eq!(
        resolve_remote_operate_access(Some(&permissions), false, false),
        OperateAccess::Denied
    );
    permissions.permissions = Some(vec![PROVIDERS_MANAGE_SCOPE.to_owned()]);
    assert_eq!(
        resolve_remote_operate_access(Some(&permissions), false, false),
        OperateAccess::Granted
    );
    assert_eq!(
        resolve_remote_operate_access(None, true, false),
        OperateAccess::Pending
    );
    assert_eq!(
        resolve_remote_operate_access(None, false, false),
        OperateAccess::Denied
    );
    assert_eq!(
        resolve_remote_operate_access(Some(&legacy_without_auth), false, true),
        OperateAccess::Denied
    );

    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Error,
            true,
            &OperateAccess::Granted
        ),
        ProviderEnvironmentAccess::Error
    );
    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Disconnected,
            true,
            &OperateAccess::Granted
        ),
        ProviderEnvironmentAccess::Unavailable
    );
    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Connected,
            false,
            &OperateAccess::Granted
        ),
        ProviderEnvironmentAccess::LoadingConfig
    );
    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Connected,
            true,
            &OperateAccess::Pending
        ),
        ProviderEnvironmentAccess::LoadingPermissions
    );
    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Connected,
            true,
            &OperateAccess::Denied
        ),
        ProviderEnvironmentAccess::ReadOnly
    );
    assert_eq!(
        classify_provider_environment_access(
            &ConnectionPhase::Connected,
            true,
            &OperateAccess::Granted
        ),
        ProviderEnvironmentAccess::Editable
    );
}

#[test]
fn secret_references_follow_the_one_password_definition() {
    assert_eq!(
        decode_secret_reference("personal", " op://vault/item/field "),
        Some(SecretReference {
            provider: "personal".to_owned(),
            reference: "op://vault/item/field".to_owned()
        })
    );
    assert_eq!(
        decode_secret_reference("-bad", "op://vault/item/field"),
        None
    );
    assert_eq!(decode_secret_reference("personal", "   "), None);
    assert_eq!(
        decode_secret_reference("personal", "op://vault/item/field\nnext"),
        None
    );
    let too_long = format!("op://{}", "a".repeat(SECRET_REFERENCE_MAX_LENGTH));
    assert_eq!(decode_secret_reference("personal", &too_long), None);
    for valid in [
        "op://vault/item/field",
        "op://vault/my item/field",
        "op://vault/item/field/section",
        "op://vault/item/field?attribute=x",
        "op://v.a-u_l/t/i/f",
    ] {
        assert!(is_one_password_reference(valid), "{valid}");
    }
    for invalid in [
        "op://vault/item",
        "op://vault//item/field",
        "op://vault/ item/field",
        "op://vault/item /field",
        "op://vault/item/field/",
        "op://vault/item/field/section/extra",
        "op://vault/item/field?Foo=x",
        "op://vault/item/field?attribute=",
        "op://vault/item/field?attribute=a b",
        "op://vault/item/field?attribute=a=b",
        "http://vault/item/field",
        "vault/item/field",
    ] {
        assert!(!is_one_password_reference(invalid), "{invalid}");
    }
    let long_reference = format!("op://vault/{}/field", "a".repeat(1030));
    assert!(!is_one_password_reference(&long_reference));

    let mut one_password = SecretSourceState::new(
        None,
        vec![one_password_source("personal")],
        None,
        true,
        true,
    );
    one_password.pending_provider = Some("personal".to_owned());
    assert_eq!(
        one_password.reference_placeholder(),
        Some(copy::ONE_PASSWORD_REFERENCE_PLACEHOLDER)
    );
    assert_eq!(
        one_password.invalid_reference_message(),
        copy::ONE_PASSWORD_REFERENCE_HINT
    );
    assert_eq!(one_password.label, copy::SECRET);
    assert_eq!(one_password.source_aria_label(), "Secret source");
    assert_eq!(one_password.reference_aria_label(), "Secret reference");
    let generic = SecretSourceState::new(
        None,
        vec![SecretSource {
            id: "other".to_owned(),
            kind: "other_kind".to_owned(),
            label: "Other".to_owned(),
        }],
        None,
        true,
        true,
    );
    assert_eq!(generic.reference_placeholder(), None);
    assert_eq!(
        generic.invalid_reference_message(),
        copy::INVALID_SECRET_REFERENCE
    );
}

#[test]
fn secret_sources_need_both_flags_and_supported_providers() {
    let model = SecretsModel::recorded();
    let providers = model.providers();
    let sources = secret_sources(true, true, providers);
    let ids: Vec<&str> = sources.iter().map(|source| source.id.as_str()).collect();
    assert_eq!(ids, ["personal", "work"]);
    assert_eq!(sources[0].label, "Personal");
    assert!(secret_sources(false, true, providers).is_empty());
    assert!(secret_sources(true, false, providers).is_empty());
}

#[test]
fn secret_source_state_handles_selection_commit_and_checking() {
    let (actions, on_action) = sink();
    let sources = vec![
        one_password_source("personal"),
        SecretSource {
            id: "work".to_owned(),
            kind: ONE_PASSWORD_KIND.to_owned(),
            label: "Work".to_owned(),
        },
    ];
    let mut state = SecretSourceState::new(None, sources, None, true, true);
    assert!(state.source_visible());
    assert_eq!(state.provider(), None);
    assert_eq!(state.source_title(), copy::VALUE_SOURCE);
    assert_eq!(state.reference_value(), "");

    let outcome = state.select_source(Some("personal"));
    assert_eq!(outcome.change, SecretValueChange::None);
    assert!(!outcome.validity);
    assert_eq!(state.provider().as_deref(), Some("personal"));
    assert_eq!(state.pending_provider.as_deref(), Some("personal"));
    assert_eq!(state.source_title(), "Personal");

    let outcome = state.commit_reference("not-a-reference");
    assert_eq!(outcome.change, SecretValueChange::None);
    assert!(!outcome.validity);
    assert_eq!(state.rejected_reference.as_deref(), Some("not-a-reference"));
    assert_eq!(state.reference_value(), "not-a-reference");

    let outcome = state.commit_reference("op://vault/item/field");
    assert_eq!(
        outcome.change,
        SecretValueChange::Set(SecretReference {
            provider: "personal".to_owned(),
            reference: "op://vault/item/field".to_owned()
        })
    );
    assert!(outcome.validity);
    assert_eq!(state.pending_provider, None);
    assert_eq!(state.rejected_reference, None);
    assert!(state.check_button_visible(true));
    assert!(!state.check_button_visible(false));

    let (key, generation) = state
        .start_check("local", &on_action, false)
        .expect("check starts");
    assert_eq!(key, "personal\u{0}op://vault/item/field");
    let expected = SecretAction::CheckSecret {
        environment_id: "local".to_owned(),
        source: SecretReference {
            provider: "personal".to_owned(),
            reference: "op://vault/item/field".to_owned(),
        },
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));
    assert_eq!(state.check_description(), copy::CHECKING_SECRET);
    assert_eq!(state.check_aria_label(), "Check Secret");
    assert_eq!(state.start_check("local", &on_action, false), None);
    assert_eq!(state.start_check("local", &on_action, true), None);
    assert!(!state.finish_check(&key, generation + 1, Ok(())));
    assert!(!state.finish_check("other", generation, Ok(())));
    assert!(state.finish_check(&key, generation, Ok(())));
    assert_eq!(state.check_description(), copy::SECRET_RESOLVED);
    assert_eq!(state.check_aria_label(), "Check Secret resolved");

    let (key, generation) = state
        .start_check("local", &on_action, false)
        .expect("second check starts");
    assert!(state.finish_check(&key, generation, Err("Vault is locked.".to_owned())));
    assert_eq!(state.check_description(), "Vault is locked.");
    assert_eq!(
        state.check_aria_label(),
        "Check Secret failed: Vault is locked."
    );
    let reached = state
        .start_check("local", &on_action, false)
        .expect("third check starts");
    assert!(state.finish_check(
        &reached.0,
        reached.1,
        Err(copy::COULD_NOT_REACH_SERVER.to_owned())
    ));
    assert_eq!(state.check_description(), copy::COULD_NOT_REACH_SERVER);

    let mut denied = SecretSourceState::new(
        None,
        vec![one_password_source("personal")],
        None,
        true,
        false,
    );
    assert_eq!(denied.check_description(), copy::CANNOT_CHECK_SECRETS);
    assert_eq!(denied.start_check("local", &on_action, false), None);
    let mut unsupported = SecretSourceState::new(
        None,
        vec![one_password_source("personal")],
        None,
        false,
        true,
    );
    assert_eq!(unsupported.start_check("local", &on_action, false), None);

    let outcome = state.select_source(Some("work"));
    assert_eq!(outcome.change, SecretValueChange::None);
    assert!(!outcome.validity);
    assert_eq!(state.provider().as_deref(), Some("work"));
    assert_eq!(state.reference_value(), "");
    let outcome = state.commit_reference("op://vault/work/token");
    assert!(matches!(outcome.change, SecretValueChange::Set(_)));
    assert_eq!(
        state.secret,
        Some(SecretReference {
            provider: "work".to_owned(),
            reference: "op://vault/work/token".to_owned()
        })
    );

    let outcome = state.commit_reference("   ");
    assert_eq!(outcome.change, SecretValueChange::Clear);
    assert!(outcome.validity);
    assert_eq!(state.secret, None);

    let outcome = state.select_source(None);
    assert_eq!(outcome.change, SecretValueChange::None);
    assert!(outcome.validity);
    assert_eq!(state.provider(), None);

    let mut cleared = SecretSourceState::new(
        None,
        vec![one_password_source("personal")],
        Some(SecretReference {
            provider: "personal".to_owned(),
            reference: "op://vault/item/field".to_owned(),
        }),
        true,
        true,
    );
    let outcome = cleared.select_source(None);
    assert_eq!(outcome.change, SecretValueChange::Clear);
    assert!(outcome.validity);
    assert_eq!(cleared.secret, None);
    assert_eq!(cleared.provider(), None);

    let committed_unknown = SecretSourceState::new(
        None,
        Vec::new(),
        Some(SecretReference {
            provider: "removed".to_owned(),
            reference: "op://vault/item/field".to_owned(),
        }),
        true,
        true,
    );
    assert!(committed_unknown.source_visible());
    assert_eq!(committed_unknown.source_title(), "removed");
    assert_eq!(committed_unknown.provider().as_deref(), Some("removed"));
}

#[test]
fn environment_states_cover_loading_failed_empty_read_only_disconnected_and_update() {
    let model = SecretsModel::recorded();
    assert_eq!(
        model.state(),
        SecretsScreenState::Loaded {
            access: ProviderEnvironmentAccess::Editable,
            read_only: false
        }
    );
    assert!(model.can_edit());

    let mut read_only = SecretsModel::recorded();
    if let Some(environment) = &mut read_only.environment {
        environment.session = Some(session(&["orchestration:read"]));
    }
    assert_eq!(
        read_only.state(),
        SecretsScreenState::Loaded {
            access: ProviderEnvironmentAccess::ReadOnly,
            read_only: true
        }
    );
    assert!(!read_only.can_edit());

    let mut project = SecretsModel::recorded();
    if let Some(environment) = &mut project.environment {
        environment.project_scoped = true;
    }
    assert!(matches!(
        project.state(),
        SecretsScreenState::Loaded {
            read_only: true,
            ..
        }
    ));
    assert!(!project.can_edit());

    let mut pending = SecretsModel::recorded();
    if let Some(environment) = &mut pending.environment {
        environment.session = None;
        environment.session_pending = true;
    }
    assert_eq!(pending.state(), SecretsScreenState::Loading);

    let mut no_config = SecretsModel::recorded();
    if let Some(environment) = &mut no_config.environment {
        environment.has_server_config = false;
    }
    assert_eq!(no_config.state(), SecretsScreenState::Loading);

    let mut needs_update = SecretsModel::recorded();
    if let Some(environment) = &mut needs_update.environment {
        environment.supports_secret_provider_settings = false;
    }
    assert_eq!(needs_update.state(), SecretsScreenState::NeedsUpdate);

    let mut loading = SecretsModel::recorded();
    if let Some(environment) = &mut loading.environment {
        environment.load = SecretSettingsLoad::Loading;
    }
    assert_eq!(loading.state(), SecretsScreenState::Loading);

    let mut failed = SecretsModel::recorded();
    if let Some(environment) = &mut failed.environment {
        environment.load = SecretSettingsLoad::Failed("The server did not answer.".to_owned());
    }
    assert_eq!(
        failed.state(),
        SecretsScreenState::Failed("The server did not answer.".to_owned())
    );

    let mut disconnected = SecretsModel::recorded();
    if let Some(environment) = &mut disconnected.environment {
        environment.phase = ConnectionPhase::Disconnected;
    }
    assert_eq!(disconnected.state(), SecretsScreenState::Disconnected);
    let mut errored = SecretsModel::recorded();
    if let Some(environment) = &mut errored.environment {
        environment.phase = ConnectionPhase::Error;
    }
    assert_eq!(errored.state(), SecretsScreenState::Disconnected);
    assert_eq!(
        SecretsModel::from_fixture(&json!({})).state(),
        SecretsScreenState::Disconnected
    );

    let mut empty = SecretsModel::recorded();
    if let Some(environment) = &mut empty.environment {
        environment.providers.clear();
    }
    assert!(matches!(
        empty.state(),
        SecretsScreenState::Loaded {
            read_only: false,
            ..
        }
    ));
    assert!(empty.providers().is_empty());
}

#[test]
fn dialog_and_remove_actions_go_through_the_central_callback() {
    let (actions, on_action) = sink();
    let mut model = SecretsModel::recorded();
    model.open_add();
    assert!(matches!(
        model.dialog.as_ref().map(|dialog| &dialog.target),
        Some(SecretProviderTarget::Add)
    ));
    assert_eq!(
        model
            .dialog
            .as_ref()
            .map(|dialog| dialog.existing_ids.len()),
        Some(3)
    );
    model.patch_draft(|draft| {
        draft.name = " 1Password team ".to_owned();
        draft.account = "my.1password.com".to_owned();
    });
    model.save_dialog(&on_action);
    assert!(model.dialog.is_none());
    let expected = SecretAction::UpdateSettings {
        environment_id: "local".to_owned(),
        patch: SecretSettingsPatch {
            secret_providers: vec![(
                "1password-team".to_owned(),
                Some(SecretProviderConfig::one_password(
                    "1Password team",
                    "my.1password.com",
                )),
            )],
        },
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));

    let count = actions.lock().unwrap().len();
    model.open_add();
    model.patch_draft(|draft| {
        draft.account = "--help".to_owned();
    });
    model.save_dialog(&on_action);
    assert_eq!(actions.lock().unwrap().len(), count);
    let issues = model.visible_dialog_issues();
    assert_eq!(issues.name.as_deref(), Some(copy::NAME_REQUIRED));
    assert_eq!(issues.account.as_deref(), Some(copy::ACCOUNT_INVALID));
    model.patch_draft(|draft| {
        draft.name = "x".repeat(100);
        draft.account = "a".repeat(300);
    });
    let dialog = model.dialog.as_ref().expect("dialog stays open");
    assert_eq!(
        dialog.draft.name.encode_utf16().count(),
        SECRET_PROVIDER_NAME_MAX_LENGTH
    );
    assert_eq!(
        dialog.draft.account.encode_utf16().count(),
        SECRET_PROVIDER_ACCOUNT_MAX_LENGTH
    );
    model.close_dialog();
    assert!(model.dialog.is_none());

    model.open_edit("legacy");
    assert!(model.dialog.is_none());
    model.open_edit("personal");
    let dialog = model.dialog.as_ref().expect("edit dialog");
    assert_eq!(dialog.draft.name, "Personal");
    assert_eq!(dialog.draft.account, "my.example.test");
    assert_eq!(dialog.existing_label.as_deref(), Some("Personal"));
    assert_eq!(
        dialog.target,
        SecretProviderTarget::Edit("personal".to_owned())
    );
    model.patch_draft(|draft| {
        draft.name = "Personal (team)".to_owned();
    });
    model.save_dialog(&on_action);
    let expected = SecretAction::UpdateSettings {
        environment_id: "local".to_owned(),
        patch: SecretSettingsPatch {
            secret_providers: vec![(
                "personal".to_owned(),
                Some(SecretProviderConfig::one_password(
                    "Personal (team)",
                    "my.example.test",
                )),
            )],
        },
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));

    let count = actions.lock().unwrap().len();
    model.request_remove("personal");
    let target = model.remove_target.as_ref().expect("remove target");
    assert_eq!(target.label, "Personal");
    assert_eq!(target.uses.len(), 7);
    model.cancel_remove();
    assert!(model.remove_target.is_none());
    assert_eq!(actions.lock().unwrap().len(), count);

    model.request_remove("legacy");
    assert_eq!(
        model.remove_target.as_ref().map(|target| target.uses.len()),
        Some(0)
    );
    model.confirm_remove(&on_action);
    assert!(model.remove_target.is_none());
    assert_eq!(model.busy.as_deref(), Some("legacy"));
    let expected = SecretAction::UpdateSettings {
        environment_id: "local".to_owned(),
        patch: SecretSettingsPatch {
            secret_providers: vec![("legacy".to_owned(), None)],
        },
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));

    let count = actions.lock().unwrap().len();
    model.refresh(&on_action);
    let expected = SecretAction::RefreshSettings {
        environment_id: "local".to_owned(),
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));
    assert_eq!(actions.lock().unwrap().len(), count + 1);

    let mut denied = SecretsModel::recorded();
    if let Some(environment) = &mut denied.environment {
        environment.session_error = true;
    }
    let before = actions.lock().unwrap().len();
    denied.open_add();
    denied.request_remove("personal");
    denied.confirm_remove(&on_action);
    assert!(denied.dialog.is_none());
    assert!(denied.remove_target.is_none());
    assert_eq!(actions.lock().unwrap().len(), before);
}

#[test]
fn redacting_and_revealing_the_account_never_hides_the_real_value_by_default() {
    let raw = "my.example.test";
    let redacted = redacted_placeholder(raw);
    assert_eq!(redacted.chars().count(), raw.chars().count());
    for (raw_char, hidden_char) in raw.chars().zip(redacted.chars()) {
        if matches!(raw_char, '.' | '@' | '-' | '_') {
            assert_eq!(raw_char, hidden_char);
        }
    }
    assert_ne!(redacted, raw);
    assert_eq!(redacted_placeholder(raw), redacted);

    let mut model = SecretsModel::recorded();
    let entry = model.provider("personal").expect("personal").clone();
    assert_eq!(model.account_display(&entry), Some(redacted.clone()));
    model.toggle_account_reveal("personal");
    assert_eq!(model.account_display(&entry), Some(raw.to_owned()));
    model.toggle_account_reveal("personal");
    assert_eq!(model.account_display(&entry), Some(redacted.clone()));
    let legacy = model.provider("legacy").expect("legacy").clone();
    assert_eq!(model.account_display(&legacy), None);
}

#[test]
fn recorded_fixture_is_sanitized_and_has_no_secret_values() {
    let model = SecretsModel::recorded();
    let environment = model.environment().expect("environment");
    assert_eq!(environment.environment_id, "local");
    assert_eq!(environment.phase, ConnectionPhase::Connected);
    assert_eq!(model.providers().len(), 3);
    assert!(matches!(
        classify_secret_provider(&model.provider("personal").unwrap().config),
        ClassifiedSecretProvider::OnePassword { .. }
    ));
    assert!(matches!(
        classify_secret_provider(&model.provider("legacy").unwrap().config),
        ClassifiedSecretProvider::Unsupported
    ));
    let fixture = include_str!("fixture.json").replace(ONE_PASSWORD_KIND, "");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "password",
        "Bearer ",
        "sk-",
        "ghp_",
        "-----BEGIN",
    ] {
        assert!(!fixture.contains(forbidden), "fixture contains {forbidden}");
    }
    for instance in &environment.settings.provider_instances {
        for variable in &instance.environment {
            if let SecretValue::Reference(reference) = &variable.value {
                assert!(reference.reference.starts_with("op://"));
            }
        }
    }
    for host in &environment.settings.source_control_hosts {
        for (_, value) in &host.tokens {
            if let SecretValue::Reference(reference) = value {
                assert!(reference.reference.starts_with("op://"));
            }
        }
    }
}

#[test]
fn every_used_string_exists_in_the_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/SecretsSettings.tsx",
        "apps/web/src/components/settings/SecretProviderDialog.tsx",
        "apps/web/src/components/settings/SecretSourceInput.tsx",
        "apps/web/src/components/settings/SecretProviderDialog.logic.ts",
        "apps/web/src/components/settings/SecretsSettings.logic.ts",
        "apps/web/src/components/settings/ProviderSettingsPanel.logic.ts",
        "apps/web/src/components/settings/RedactedSensitiveText.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/AcpSessionManagementSection.tsx",
        "apps/web/src/components/agentsWorkspace/AgentInspector.tsx",
        "packages/secret-provider-onepassword/src/shared/definition.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let sources = sources.replace("<Var>", "").replace("</Var>", "");
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::SECRETS,
        copy::SECRET_PROVIDERS,
        copy::ADD_PROVIDER,
        copy::NO_SECRET_PROVIDERS,
        copy::NO_SECRET_PROVIDERS_DESCRIPTION,
        copy::PROJECT_SCOPED_NOTE,
        copy::UPDATE_NEEDED,
        copy::CONNECT_DISCONNECTED,
        copy::ONE_PASSWORD_LABEL,
        copy::UNSUPPORTED_PROVIDER,
        copy::TOGGLE_ACCOUNT_VISIBILITY,
        copy::CLICK_TO_REVEAL_ACCOUNT,
        copy::CLICK_TO_HIDE_ACCOUNT,
        copy::EDIT,
        copy::REMOVE,
        copy::REMOVE_CONFIRM,
        copy::CANCEL,
        copy::REMOVE_PROVIDER,
        copy::NOTHING_READS,
        copy::THESE_READ,
        copy::VOICE_USE,
        copy::EDIT_PROVIDER,
        copy::ADD_ONE_PASSWORD,
        copy::DIALOG_DESCRIPTION,
        copy::NAME,
        copy::NAME_PLACEHOLDER,
        copy::ACCOUNT,
        copy::ACCOUNT_PLACEHOLDER,
        copy::ACCOUNT_HELP,
        copy::SAVE_CHANGES,
        copy::NAME_REQUIRED,
        copy::ACCOUNT_REQUIRED,
        copy::NAME_NEEDS_ALNUM,
        copy::NAME_EXISTS,
        copy::ACCOUNT_INVALID,
        copy::VALUE_SOURCE,
        copy::SOURCE_ARIA,
        copy::COULD_NOT_REACH_SERVER,
        copy::CANNOT_CHECK_SECRETS,
        copy::CHECK_SECRET_HINT,
        copy::CHECKING_SECRET,
        copy::SECRET_RESOLVED,
        copy::CHECK_FAILED,
        copy::CHECK_RESOLVED,
        copy::SECRET,
        copy::REFERENCE_ARIA,
        copy::INVALID_SECRET_REFERENCE,
        copy::CHECK_LABEL,
        copy::ONE_PASSWORD_REFERENCE_HINT,
        copy::ONE_PASSWORD_REFERENCE_PLACEHOLDER,
        copy::LOADING,
        copy::RETRY,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn removing_a_provider_lists_what_reads_from_it() {
    let mut target = RemoveTarget {
        provider_id: "personal".to_owned(),
        label: "Personal".to_owned(),
        uses: Vec::new(),
    };
    assert_eq!(
        view::removal_words(&target),
        "Nothing reads from Personal. The secrets themselves are untouched."
    );
    target.uses.push(SecretProviderUse {
        id: "use".to_owned(),
        label: "Voice".to_owned(),
    });
    assert!(view::removal_words(&target).ends_with("\nVoice"));
}

#[gpui_kit::test]
fn renders_every_state_and_dialog_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (_, noop) = sink();

    let mut read_only = SecretsModel::recorded();
    if let Some(environment) = &mut read_only.environment {
        environment.session = Some(session(&["orchestration:read"]));
    }
    let mut project = SecretsModel::recorded();
    if let Some(environment) = &mut project.environment {
        environment.project_scoped = true;
    }
    let mut empty = SecretsModel::recorded();
    if let Some(environment) = &mut empty.environment {
        environment.providers.clear();
    }
    let mut loading = SecretsModel::recorded();
    if let Some(environment) = &mut loading.environment {
        environment.load = SecretSettingsLoad::Loading;
    }
    let mut failed = SecretsModel::recorded();
    if let Some(environment) = &mut failed.environment {
        environment.load = SecretSettingsLoad::Failed("The server did not answer.".to_owned());
    }
    let mut disconnected = SecretsModel::recorded();
    if let Some(environment) = &mut disconnected.environment {
        environment.phase = ConnectionPhase::Disconnected;
    }
    let mut needs_update = SecretsModel::recorded();
    if let Some(environment) = &mut needs_update.environment {
        environment.supports_secret_provider_settings = false;
    }
    let mut add_dialog = SecretsModel::recorded();
    add_dialog.open_add();
    add_dialog.patch_draft(|draft| {
        draft.name = "Work".to_owned();
        draft.account = "team.example.test".to_owned();
    });
    let mut invalid_dialog = SecretsModel::recorded();
    invalid_dialog.open_add();
    invalid_dialog.patch_draft(|draft| {
        draft.account = "--help".to_owned();
    });
    if let Some(dialog) = &mut invalid_dialog.dialog {
        dialog.submitted = true;
    }
    let mut edit_dialog = SecretsModel::recorded();
    edit_dialog.open_edit("personal");
    let mut remove_confirm = SecretsModel::recorded();
    remove_confirm.request_remove("personal");
    let mut remove_empty = SecretsModel::recorded();
    remove_empty.request_remove("legacy");
    let mut revealed = SecretsModel::recorded();
    revealed.toggle_account_reveal("personal");

    let models = [
        ("recorded", SecretsModel::recorded()),
        ("read_only", read_only),
        ("project", project),
        ("empty", empty),
        ("loading", loading),
        ("failed", failed),
        ("disconnected", disconnected),
        ("needs_update", needs_update),
        ("add_dialog", add_dialog),
        ("invalid_dialog", invalid_dialog),
        ("edit_dialog", edit_dialog),
        ("remove_confirm", remove_confirm),
        ("remove_empty", remove_empty),
        ("revealed", revealed),
        ("no_environment", SecretsModel::from_fixture(&json!({}))),
    ];
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        for (_, model) in &models {
            let opening =
                cx.update(|cx| open_screen(cx, theme.clone(), model.clone(), Arc::clone(&noop)));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the secrets screen opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the secrets screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn reads_the_servers_settings_and_keeps_only_references() {
    let reference = |provider: &str| json!({ "provider": provider, "reference": "op://a/b/c" });
    let config = json!({
        "environment": { "label": "This machine" },
        "secretProviderSettings": true,
        "settings": {
            "secretProviders": {
                "work": { "kind": "onePassword", "label": "Work", "config": { "account": "team.example.test" } }
            },
            "providerInstances": {
                "claude": {
                    "driver": "claudeAgent",
                    "environment": [
                        { "name": "TOKEN", "value": reference("work") },
                        { "name": "PLAIN", "value": "typed-value" }
                    ]
                },
                "antigravity": { "driver": "antigravity", "config": { "apiKey": reference("work") } }
            },
            "sourceControlHosts": { "github": { "tokens": { "github.com": reference("work") } } },
            "usageLimitSources": {
                "hub": { "url": "https://hub.example.test", "managementKey": reference("work") }
            },
            "textGenerators": {},
            "easDeviceHosts": [],
            "simlockDeviceHosts": [],
            "cloudSpeechCredentials": { "openai": reference("work") }
        }
    });
    let model = SecretsModel::from_config(&config, true);
    let labels: Vec<String> = model
        .uses_for("work")
        .into_iter()
        .map(|found| found.label)
        .collect();
    for label in [
        "Claude · TOKEN",
        "Antigravity · API key",
        "GitHub · github.com",
        "https://hub.example.test · Management Key",
        "Voice · OpenAI",
    ] {
        assert!(
            labels.iter().any(|found| found == label),
            "{label}: {labels:?}"
        );
    }
    assert!(!format!("{model:?}").contains("typed-value"));
    assert!(matches!(model.state(), SecretsScreenState::Loaded { .. }));
    assert!(model.can_edit());
    assert!(!SecretsModel::from_config(&config, false).can_edit());
}

#[test]
fn a_change_is_a_patch_of_the_settings() {
    let patch = SecretSettingsPatch {
        secret_providers: vec![("work".to_owned(), None)],
    };
    assert_eq!(
        patch.to_json(),
        json!({ "secretProviders": { "work": null } })
    );
}
