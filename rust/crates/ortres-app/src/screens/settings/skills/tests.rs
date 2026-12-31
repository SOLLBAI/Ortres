use core::prelude::v1::test;

use super::*;
use std::cell::RefCell;

fn fixture_result() -> AgentAssetsResult {
    AgentAssetsResult {
        library_path: "/app/library".to_owned(),
        skills: vec![
            AgentAssetSkill {
                name: "release-checklist".into(),
                slug: "release-checklist".into(),
                description: Some("Run the release checklist before tagging.".into()),
                directory: "/app/library/skills/release-checklist".into(),
                origin: "library".into(),
                source: "Library".into(),
            },
            AgentAssetSkill {
                name: "Project Notes".into(),
                slug: "project-notes".into(),
                description: None,
                directory: "/workspace/demo/.claude/skills/project-notes".into(),
                origin: "project".into(),
                source: "Project".into(),
            },
        ],
        mcp_servers: vec![
            AgentAssetMcpServer {
                name: "docs-search".into(),
                url: Some("https://mcp.example.test/sse".into()),
                command: None,
                transport: "http".into(),
                path: "/app/library/mcp.json".into(),
                origin: "library".into(),
                source: "Library".into(),
                disabled: false,
            },
            AgentAssetMcpServer {
                name: "local-tools".into(),
                url: None,
                command: Some("node demo-server.mjs".into()),
                transport: "stdio".into(),
                path: "/workspace/demo/.mcp.json".into(),
                origin: "project".into(),
                source: "Project".into(),
                disabled: true,
            },
        ],
    }
}

fn fixture_marketplace() -> Vec<MarketplaceItem> {
    vec![
        MarketplaceItem {
            id: "acme/release-checklist".into(),
            category: "skill".into(),
            installation: Some(MarketplaceInstallation {
                update_available: true,
            }),
        },
        MarketplaceItem {
            id: "acme/project-notes".into(),
            category: "skill".into(),
            installation: Some(MarketplaceInstallation {
                update_available: false,
            }),
        },
        MarketplaceItem {
            id: "acme/docs-search".into(),
            category: "mcp".into(),
            installation: Some(MarketplaceInstallation {
                update_available: true,
            }),
        },
    ]
}

fn loaded(can_install: bool) -> ScreenState {
    let mut state = ScreenState::loaded(
        "env-fixture",
        Connection::Connected { can_install },
        fixture_result(),
    );
    state.marketplace = fixture_marketplace();
    state
}

#[test]
fn every_screen_string_is_verbatim_from_the_web_sources() {
    let settings = include_str!(
        "../../../../../../../apps/web/src/components/settings/AgentAssetsSettings.tsx"
    );
    let marketplace = include_str!(
        "../../../../../../../apps/web/src/components/marketplace/marketplace.logic.ts"
    );
    let sources = [
        s::RESTART_REQUIRED_MESSAGE,
        s::SHARED_APP_LIBRARY,
        s::UPDATE,
        s::REMOVE,
        s::DISABLED,
        s::LOADING_SKILLS,
        s::LOADING_MCP_SERVERS,
        s::NO_SKILLS_INSTALLED,
        s::SKILLS_EMPTY_HINT,
        s::NO_MCP_SERVERS_INSTALLED,
        s::MCP_EMPTY_HINT,
        s::CHOOSE_ENVIRONMENT,
        s::ADD_TO_LIBRARY,
        s::COULD_NOT_IMPORT_SKILL,
        s::THE_IMPORT_FAILED,
        s::COULD_NOT_UPDATE_SKILL,
        s::THE_UPDATE_FAILED,
        s::COULD_NOT_REMOVE_SKILL,
        s::THE_REMOVAL_FAILED,
        s::COULD_NOT_REMOVE_MCP,
        s::COULD_NOT_UPDATE_MCP,
        s::THE_SCAN_FAILED,
        s::SKILLS_TITLE,
        s::MCP_TITLE,
    ];
    for text in sources {
        assert!(settings.contains(text), "missing from web source: {text}");
    }
    for template in [
        "Updated {name}",
        "Removed {name}",
        "Enable {name}",
        "Disable {name}",
    ] {
        assert!(settings.contains(template), "missing template: {template}");
    }
    assert_eq!(s::updated_name("x"), "Updated x");
    assert_eq!(s::removed_name("x"), "Removed x");
    assert_eq!(s::enable_name("x"), "Enable x");
    assert_eq!(s::disable_name("x"), "Disable x");
    assert!(marketplace.contains("item.category === \"skill\""));
    assert!(marketplace.contains("updateAvailable === true"));
}

#[test]
fn recorded_fixture_has_no_secrets_or_real_names_or_paths() {
    let raw = include_str!("fixture.json");
    for forbidden in [
        "sk-", "ghp_", "Bearer ", "password", "secret", "C:\\\\", "/home/", "/Users/", "token=",
    ] {
        assert!(
            !raw.to_lowercase().contains(&forbidden.to_lowercase()),
            "fixture contains {forbidden}"
        );
    }
    assert!(raw.contains("\"slug\": \"release-checklist\""));
    assert!(raw.contains("\"disabled\": true"));
    assert!(raw.contains("\"libraryPath\": \"/app/library\""));
    assert_eq!(fixture_result().skills.len(), 2);
    assert_eq!(fixture_result().mcp_servers.len(), 2);
    assert_eq!(fixture_marketplace().len(), 3);
}

#[test]
fn skill_update_item_matches_lowercase_slug_and_available_update() {
    let items = fixture_marketplace();
    assert_eq!(
        skill_update_item(&items, "release-checklist").unwrap().id,
        "acme/release-checklist"
    );
    assert_eq!(
        skill_update_item(&items, "RELEASE-CHECKLIST").unwrap().id,
        "acme/release-checklist"
    );
    assert!(skill_update_item(&items, "project-notes").is_none());
    assert!(skill_update_item(&items, "docs-search").is_none());
    assert_eq!(update_items(&items).len(), 2);
    assert_eq!(
        marketplace_item_slug("acme:release-checklist"),
        "release-checklist"
    );
}

#[test]
fn library_detection_and_origin_badges_match_web_rules() {
    let result = fixture_result();
    assert!(is_library_skill(&result.skills[0]));
    assert!(!is_library_skill(&result.skills[1]));
    assert!(already_in_library(&result, &result.skills[0]));
    assert!(!already_in_library(&result, &result.skills[1]));
    let mut clone = result.skills[1].clone();
    clone.slug = "RENAMED".into();
    clone.name = "Release-Checklist".into();
    assert!(
        already_in_library(&result, &clone),
        "case-insensitive name/slug collision"
    );
    assert_eq!(
        origin_badge("library", "Library").label,
        s::SHARED_APP_LIBRARY
    );
    assert!(!origin_badge("library", "Library").outline);
    assert_eq!(origin_badge("project", "Project").label, "Project");
    assert!(origin_badge("project", "Project").outline);
    assert_eq!(origin_badge("harness", "Harness").label, "Harness");
    assert_eq!(
        mcp_detail(&result.mcp_servers[0]),
        "https://mcp.example.test/sse"
    );
    assert_eq!(mcp_detail(&result.mcp_servers[1]), "node demo-server.mjs");
    let mut transport_only = result.mcp_servers[0].clone();
    transport_only.url = None;
    assert_eq!(mcp_detail(&transport_only), "http");
    assert!(!skill_slug_visible(&result.skills[0]));
    assert!(skill_slug_visible(&result.skills[1]));
}

#[test]
fn loading_empty_failed_denied_disconnected_and_no_environment_states() {
    let scanning = ScreenState::scanning(
        Some("env-fixture"),
        Connection::Connected { can_install: true },
    );
    assert_eq!(skills_list_state(&scanning), ListState::Scanning);
    assert_eq!(mcp_list_state(&scanning), ListState::Scanning);
    assert!(
        super::view(&scanning, &Theme::dark(), 600.0, 0)
            .failure
            .is_none()
    );

    let empty = ScreenState::loaded(
        "env-fixture",
        Connection::Connected { can_install: true },
        AgentAssetsResult {
            library_path: "/app/library".into(),
            ..Default::default()
        },
    );
    assert_eq!(skills_list_state(&empty), ListState::Empty);
    assert_eq!(mcp_list_state(&empty), ListState::Empty);
    let empty_view = super::view(&empty, &Theme::dark(), 600.0, 0);
    assert_eq!(empty_view.elements.len(), 2);
    assert!(
        matches!(&empty_view.elements[0], SectionRow::Empty { title, .. } if *title == s::NO_SKILLS_INSTALLED)
    );

    let mut failed = scanning.clone();
    failed.scan = ScanState::Failed(scan_error_message("Unknown request tag: listAgentAssets"));
    assert_eq!(skills_list_state(&failed), ListState::Empty);
    assert_eq!(failed.failed_message(), Some(s::RESTART_REQUIRED_MESSAGE));
    assert_eq!(scan_error_message(""), s::THE_SCAN_FAILED);
    assert_eq!(scan_error_message("disk unreadable"), "disk unreadable");
    assert_eq!(
        action_error_description("", s::THE_UPDATE_FAILED),
        s::THE_UPDATE_FAILED
    );
    assert_eq!(
        action_error_description("Unknown request tag", s::THE_UPDATE_FAILED),
        s::RESTART_REQUIRED_MESSAGE
    );

    let mut denied = loaded(false);
    denied.connection = Connection::Denied;
    assert!(denied.denied_visible());
    assert!(!denied.can_change());
    assert!(super::view(&denied, &Theme::dark(), 600.0, 0).denied);
    let denied_view = super::view(&denied, &Theme::dark(), 600.0, 0);
    for row in denied_view.elements {
        if let SectionRow::Skill {
            add_button,
            remove,
            update,
            ..
        } = row
        {
            assert!(
                !add_button && !remove && !update,
                "no permission must hide mutations"
            );
        }
    }

    let mut disconnected = scanning.clone();
    disconnected.connection = Connection::Disconnected("Connection lost".into());
    let disconnected_view = super::view(&disconnected, &Theme::dark(), 600.0, 0);
    assert_eq!(
        disconnected_view.disconnected.as_deref(),
        Some("Connection lost")
    );
    assert!(!disconnected.can_change());

    let no_env = ScreenState::scanning(None, Connection::Denied);
    assert!(no_env.choose_environment_visible());
    assert!(!no_env.scanning_visible());
    assert_eq!(skills_list_state(&no_env), ListState::Empty);
    let no_env_view = super::view(&no_env, &Theme::dark(), 600.0, 0);
    assert!(no_env_view.no_environment);
}

#[test]
fn permission_and_origin_gate_every_mutation() {
    let state = loaded(true);
    assert_eq!(
        mutation_for_skill(&state, 0, SkillAction::Update).unwrap(),
        Mutation::UpdateSkill {
            directory: "/app/library/skills/release-checklist".into(),
            item_id: "acme/release-checklist".into()
        }
    );
    assert_eq!(
        mutation_for_skill(&state, 1, SkillAction::AddToLibrary).unwrap(),
        Mutation::InstallSkill {
            directory: "/workspace/demo/.claude/skills/project-notes".into()
        }
    );
    assert!(
        mutation_for_skill(&state, 1, SkillAction::Remove).is_none(),
        "project skill can only be added, not removed"
    );
    assert!(mutation_for_skill(&state, 1, SkillAction::Update).is_none());
    assert_eq!(
        mutation_for_skill(&state, 0, SkillAction::Remove).unwrap(),
        Mutation::RemoveSkill {
            directory: "/app/library/skills/release-checklist".into(),
            slug: "release-checklist".into()
        }
    );
    assert_eq!(
        mutation_for_mcp(&state, 0, McpAction::Toggle(false)).unwrap(),
        Mutation::SetMcpEnabled {
            name: "docs-search".into(),
            enabled: false
        }
    );
    assert_eq!(
        mutation_for_mcp(&state, 0, McpAction::Remove).unwrap(),
        Mutation::RemoveMcp {
            name: "docs-search".into()
        }
    );
    assert!(
        mutation_for_mcp(&state, 1, McpAction::Remove).is_none(),
        "project MCP server is read-only"
    );
    let mut no_perm = loaded(false);
    no_perm.connection = Connection::Denied;
    assert!(mutation_for_skill(&no_perm, 1, SkillAction::AddToLibrary).is_none());
    assert!(mutation_for_mcp(&no_perm, 0, McpAction::Remove).is_none());
}

struct Recorder {
    calls: RefCell<Vec<String>>,
}
impl SkillMutations for Recorder {
    fn list_agent_assets(&mut self, roots: &[String]) {
        self.calls
            .borrow_mut()
            .push(format!("list:{}", roots.len()));
    }
    fn install_agent_skill(&mut self, directory: &str) {
        self.calls.borrow_mut().push(format!("install:{directory}"));
    }
    fn update_marketplace_item(&mut self, item_id: &str) {
        self.calls.borrow_mut().push(format!("update:{item_id}"));
    }
    fn remove_agent_skill(&mut self, slug: &str) {
        self.calls.borrow_mut().push(format!("remove-skill:{slug}"));
    }
    fn remove_agent_mcp_server(&mut self, name: &str) {
        self.calls.borrow_mut().push(format!("remove-mcp:{name}"));
    }
    fn set_agent_mcp_server_enabled(&mut self, name: &str, enabled: bool) {
        self.calls
            .borrow_mut()
            .push(format!("toggle:{name}:{enabled}"));
    }
}

#[test]
fn callbacks_are_centralised_through_dispatch() {
    let state = loaded(true);
    let mut recorder = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    dispatch(&state, &Mutation::ListAssets, &mut recorder);
    for mutation in [
        mutation_for_skill(&state, 0, SkillAction::Update).unwrap(),
        mutation_for_skill(&state, 1, SkillAction::AddToLibrary).unwrap(),
        mutation_for_skill(&state, 0, SkillAction::Remove).unwrap(),
        mutation_for_mcp(&state, 0, McpAction::Toggle(true)).unwrap(),
        mutation_for_mcp(&state, 0, McpAction::Remove).unwrap(),
    ] {
        dispatch(&state, &mutation, &mut recorder);
    }
    assert_eq!(
        *recorder.calls.borrow(),
        vec![
            "list:0",
            "update:acme/release-checklist",
            "install:/workspace/demo/.claude/skills/project-notes",
            "remove-skill:release-checklist",
            "toggle:docs-search:true",
            "remove-mcp:docs-search"
        ]
    );
}

#[test]
fn keyboard_alone_reaches_every_row_and_action() {
    let mut state = loaded(true);
    assert_eq!(handle_key(&state, "ArrowDown"), Some(Intent::FocusSkill(1)));
    assert_eq!(
        handle_key(&state, "ArrowDown"),
        Some(Intent::FocusSkill(1)),
        "clamped at end"
    );
    assert_eq!(handle_key(&state, "ArrowUp"), Some(Intent::FocusSkill(0)));
    state.focus_skill = Some(1);
    assert_eq!(handle_key(&state, "Enter"), Some(Intent::ActivateSkill(1)));
    assert_eq!(handle_key(&state, "Delete"), Some(Intent::RemoveSkill(1)));
    state.focus_skill = Some(0);
    assert_eq!(handle_key(&state, "Delete"), Some(Intent::RemoveSkill(0)));
    assert_eq!(handle_key(&state, "Tab"), Some(Intent::FocusMcp(0)));
    state.focus_mcp = Some(1);
    assert_eq!(handle_key(&state, "Tab"), Some(Intent::FocusMcp(1)));
    state.connection = Connection::Denied;
    assert_eq!(handle_key(&state, "Delete"), None);
    let empty = ScreenState::scanning(
        Some("env-fixture"),
        Connection::Connected { can_install: true },
    );
    assert_eq!(handle_key(&empty, "ArrowDown"), None);
    assert_eq!(handle_key(&empty, "Enter"), None);
}

#[test]
fn long_lists_draw_only_the_visible_window() {
    let mut result = fixture_result();
    result.skills = (0..200)
        .map(|i| AgentAssetSkill {
            name: format!("skill-{i}"),
            slug: format!("skill-{i}"),
            description: None,
            directory: format!("/app/library/skills/skill-{i}"),
            origin: "library".into(),
            source: "Library".into(),
        })
        .collect();
    result.mcp_servers = (0..120)
        .map(|i| AgentAssetMcpServer {
            name: format!("mcp-{i}"),
            url: Some(format!("https://mcp.example.test/{i}")),
            command: None,
            transport: "http".into(),
            path: format!("/app/library/mcp-{i}.json"),
            origin: "library".into(),
            source: "Library".into(),
            disabled: false,
        })
        .collect();
    let state = ScreenState::loaded(
        "env-fixture",
        Connection::Connected { can_install: true },
        result,
    );
    let view = super::view(&state, &Theme::dark(), 900.0, 0);
    let visible: Vec<_> = view
        .elements
        .iter()
        .filter_map(|row| {
            if let SectionRow::Skill { index, .. } = row {
                Some(*index)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(visible.first(), Some(&0));
    assert!(visible.len() <= 12, "drew {} rows", visible.len());
    assert_eq!(view.rows.len(), view.elements.len());
    let scrolled = super::view(&state, &Theme::dark(), 900.0, 150);
    assert!(matches!(
        scrolled.elements.first(),
        Some(SectionRow::Skill { index: 150, .. })
    ));
    assert_eq!(visible_range(0, 0, 600.0, 56.0), 0..0);
    assert_eq!(visible_range(500, 10, 600.0, 56.0), 10..10);
    assert_eq!(scroll_offset(999, 200), 200);
}

#[test]
fn layout_is_single_column_and_full_at_ninety_pixels_width() {
    let state = loaded(true);
    for theme in [Theme::dark(), Theme::light()] {
        let view = super::view(&state, &theme, 900.0, 0);
        assert_eq!(view.layout.width, 900.0);
        assert!(view.layout.content_width <= 720.0);
        assert!(!view.layout.truncate_path);
        let narrow = ui::layout_at(420.0, theme.row_height);
        assert!(narrow.truncate_path);
        assert_eq!(view.skills_header, s::SKILLS_TITLE);
        assert_eq!(view.mcp_header, s::MCP_TITLE);
    }
}

#[test]
fn rows_project_buttons_switches_and_busy_state() {
    let mut state = loaded(true);
    state.busy_skill = Some("/app/library/skills/release-checklist".into());
    state.busy_mcp = Some("docs-search".into());
    let view = super::view(&state, &Theme::dark(), 900.0, 0);
    let lib_buttons = buttons_for_skill(&state.skills()[0], &view, 0);
    assert_eq!(
        lib_buttons
            .iter()
            .map(|b| b.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Update", "Remove"]
    );
    assert!(lib_buttons.iter().all(|b| b.disabled && b.busy));
    assert!(spinner_visible(true).is_some());
    let project_buttons = buttons_for_skill(&state.skills()[1], &view, 1);
    assert_eq!(
        project_buttons
            .iter()
            .map(|b| b.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Add to library"]
    );
    assert!(!project_buttons[0].disabled);
    let switch = switch_for_mcp(&view, 0).unwrap();
    assert!(switch.checked && switch.disabled);
    assert_eq!(switch.aria_label, "Disable docs-search");
    assert!(
        switch_for_mcp(&view, 1).is_none(),
        "project MCP row has no switch"
    );
    let badge = badge_for(&origin_badge("library", "Library"));
    assert_eq!(badge.label, s::SHARED_APP_LIBRARY);
    assert!(!badge.outline);
}

#[test]
fn idle_render_is_pure_and_repeatable() {
    let state = loaded(true);
    let theme = Theme::light();
    let first = super::view(&state, &theme, 900.0, 0);
    let second = super::view(&state, &theme, 900.0, 0);
    assert_eq!(
        first, second,
        "same state and scroll must project the same view; no timer-driven repaint"
    );
}
