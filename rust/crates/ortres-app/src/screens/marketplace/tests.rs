use core::prelude::v1::test;

use super::*;
use std::cell::RefCell;

fn base_item(id: &str, category: Category) -> MarketplaceItem {
    MarketplaceItem {
        id: id.into(),
        name: id.into(),
        summary: "Demo summary".into(),
        description: "Demo description".into(),
        publisher: "Demo Publisher".into(),
        version: Some("1.0.0".into()),
        updated_at: Some("2026-12-20T10:00:00Z".into()),
        icon: "boxes".into(),
        accent: "#336699".into(),
        category,
        tags: vec!["demo".into()],
        capabilities: vec!["one".into(), "two".into(), "three".into()],
        compatibility: Compatibility {
            platforms: vec!["macOS".into(), "Linux".into()],
            harnesses: vec!["Claude Code".into(), "Codex".into()],
            notes: None,
        },
        permissions: Vec::new(),
        source_url: None,
        repository_url: None,
        integration: None,
        mcp: None,
        skill: None,
        agent_template: None,
        installation: None,
        credential_fields: Vec::new(),
        stats: None,
    }
}
fn installation(scope: InstallScope, health: Health, enabled: bool, update: bool) -> Installation {
    Installation {
        enabled,
        health,
        scope,
        project_ids: if scope == InstallScope::Project {
            vec!["project-demo".into()]
        } else {
            Vec::new()
        },
        agent_ids: if scope == InstallScope::Agent {
            vec!["provider-demo".into()]
        } else {
            Vec::new()
        },
        configured_credential_keys: Vec::new(),
        update_available: update,
        installed_at: "2026-12-20T10:00:00Z".into(),
        updated_at: "2026-12-21T10:00:00Z".into(),
        version: Some("1.0.0".into()),
        account_label: None,
        health_message: None,
        tools: Vec::new(),
    }
}
fn integration() -> MarketplaceItem {
    let mut item = base_item("demo/integration", Category::Integration);
    item.name = "Demo Integration".into();
    item.category = Category::Integration;
    item.tags = vec!["demo".into(), "service".into()];
    item.source_url = Some("https://source.example.test/integration".into());
    item.integration = Some(IntegrationInfo {
        auth_methods: vec!["token".into()],
        capabilities: vec!["connect".into(), "sync".into()],
        docs_url: Some("https://docs.example.test/integration".into()),
    });
    item.credential_fields = vec![CredentialField {
        key: "token".into(),
        label: "Token".into(),
        description: Some("Demo token field.".into()),
        required: true,
    }];
    item
}
fn mcp_item() -> MarketplaceItem {
    let mut item = base_item("demo/mcp", Category::Mcp);
    item.name = "Demo MCP".into();
    item.mcp = Some(McpInfo {
        transport: "stdio".into(),
        command: Some("demo-mcp".into()),
        args: vec!["--demo".into()],
        required_env: vec![CredentialField {
            key: "DEMO_TOKEN".into(),
            label: "Demo Token".into(),
            description: None,
            required: true,
        }],
        tools: vec![McpTool {
            name: "demo_search".into(),
            description: Some("Search demo records.".into()),
        }],
        install_instructions: Some("Run the demo server.".into()),
    });
    item.compatibility.harnesses = vec!["Claude Code".into(), "Codex".into(), "Cursor".into()];
    item.installation = Some(installation(
        InstallScope::Global,
        Health::Ready,
        true,
        false,
    ));
    item.installation.as_mut().unwrap().tools = vec![InstalledTool {
        name: "demo_search".into(),
        description: Some("Search demo records.".into()),
        enabled: true,
    }];
    item
}
fn skill_item(installed: bool, update: bool) -> MarketplaceItem {
    let mut item = base_item("demo/skill", Category::Skill);
    item.name = "Demo Skill".into();
    item.tags = vec!["demo".into(), "docs".into()];
    item.skill = Some(SkillInfo {
        format: "markdown".into(),
        environments: vec!["Claude Code".into(), "Codex".into()],
        dependencies: Vec::new(),
        files: vec![SkillFile {
            path: "SKILL.md".into(),
            contents: "# Demo Skill".into(),
        }],
    });
    if installed {
        item.installation = Some(installation(
            InstallScope::Project,
            Health::Ready,
            true,
            update,
        ));
        item.installation.as_mut().unwrap().version = Some("1.1.0".into());
    }
    item
}
fn template_item(missing_dependency: bool) -> MarketplaceItem {
    let mut item = base_item("demo/template", Category::AgentTemplate);
    item.name = "Demo Template".into();
    item.updated_at = Some("2026-12-28T10:00:00Z".into());
    item.agent_template = Some(AgentTemplateInfo {
        role: "Demo reviewer".into(),
        recommended_tools: vec!["read".into(), "search".into()],
        recommended_model: None,
        recommended_harness: Some("Codex".into()),
        execution_behavior: "Default".into(),
        recommended_skill_ids: if missing_dependency {
            vec!["missing/skill".into()]
        } else {
            vec!["demo/skill".into()]
        },
        suggested_mcp_server_ids: vec!["demo/mcp".into()],
        instructions: "Review demo changes carefully.".into(),
    });
    item
}
fn items() -> Vec<MarketplaceItem> {
    vec![
        integration(),
        mcp_item(),
        template_item(false),
        skill_item(true, true),
    ]
}
fn machines() -> Vec<Machine> {
    vec![Machine {
        id: "env-demo".into(),
        label: "Demo Machine".into(),
    }]
}
fn ready() -> ScreenState {
    let mut state = ScreenState::ready(items(), machines());
    state.projects = vec![(
        "project-demo".into(),
        "Demo Project".into(),
        "env-demo".into(),
    )];
    state.providers.insert(
        "env-demo".into(),
        vec![("provider-demo".into(), Some("Demo Provider".into()))],
    );
    state
}
fn recorder() -> Recorder {
    Recorder {
        calls: RefCell::new(Vec::new()),
    }
}
struct Recorder {
    calls: RefCell<Vec<String>>,
}
impl MarketplaceMutations for Recorder {
    fn reload(&mut self) {
        self.calls.borrow_mut().push("reload".into());
    }
    fn select_environment(&mut self, environment_id: &str) {
        self.calls
            .borrow_mut()
            .push(format!("env:{environment_id}"));
    }
    fn install(&mut self, mutation: &Mutation) {
        self.calls
            .borrow_mut()
            .push(format!("install:{mutation:?}"));
    }
    fn configure(&mut self, mutation: &Mutation) {
        self.calls
            .borrow_mut()
            .push(format!("configure:{mutation:?}"));
    }
    fn uninstall(&mut self, item_id: &str) {
        self.calls.borrow_mut().push(format!("uninstall:{item_id}"));
    }
    fn set_enabled(&mut self, item_id: &str, enabled: bool) {
        self.calls
            .borrow_mut()
            .push(format!("enabled:{item_id}:{enabled}"));
    }
    fn test(&mut self, item_id: &str) {
        self.calls.borrow_mut().push(format!("test:{item_id}"));
    }
    fn update(&mut self, item_id: &str) {
        self.calls.borrow_mut().push(format!("update:{item_id}"));
    }
    fn set_tool_enabled(&mut self, item_id: &str, tool: &str, enabled: bool) {
        self.calls
            .borrow_mut()
            .push(format!("tool:{item_id}:{tool}:{enabled}"));
    }
    fn install_dependencies(&mut self, item_id: &str, dependency_ids: &[String]) {
        self.calls
            .borrow_mut()
            .push(format!("deps:{item_id}:{}", dependency_ids.join(",")));
    }
}

#[test]
fn every_string_is_verbatim_from_the_web_sources() {
    let page =
        include_str!("../../../../../../apps/web/src/components/marketplace/MarketplacePage.tsx");
    let card = include_str!(
        "../../../../../../apps/web/src/components/marketplace/MarketplaceItemCard.tsx"
    );
    let logic =
        include_str!("../../../../../../apps/web/src/components/marketplace/marketplace.logic.ts");
    let all = [
        s::MARKETPLACE,
        s::MARKETPLACE_TAGLINE,
        s::DISCOVER_DESC,
        s::INSTALLED_DESC,
        s::UPDATES_DESC,
        s::INTEGRATION_DESC,
        s::MCP_DESC,
        s::SKILL_DESC,
        s::AGENT_TEMPLATE_DESC,
        s::DISCOVER,
        s::INTEGRATIONS,
        s::MCP_SERVERS,
        s::SKILLS,
        s::AGENT_TEMPLATES,
        s::INSTALLED,
        s::UPDATES,
        s::INSTALLING_ON,
        s::NO_MACHINES,
        s::SEARCH_MARKETPLACE,
        s::CLEAR_TAG,
        s::MARKETPLACE_UNAVAILABLE,
        s::TRY_AGAIN,
        s::RECOMMENDED,
        s::RECENTLY_UPDATED,
        s::NAME,
        s::PUBLISHER,
        s::CLEAR,
        s::NO_RESOURCES,
        s::NO_RESOURCES_DESC,
        s::SKILLS_MCP_TITLE,
        s::SKILLS_MCP_DESC,
        s::CAPABILITIES,
        s::COMPATIBILITY,
        s::PERMISSIONS,
        s::SENSITIVE,
        s::INTEGRATION_DETAILS,
        s::DOCUMENTATION,
        s::MCP_DETAILS,
        s::REMOTE,
        s::REQUIRED_ENVIRONMENT,
        s::TOOLS,
        s::SKILL_DETAILS,
        s::SKILL_MD,
        s::AGENT_TEMPLATE_DETAILS,
        s::NONE,
        s::ANY_COMPATIBLE,
        s::DEPENDENCIES,
        s::MISSING,
        s::INSTALL_MISSING_DEPS,
        s::INSTRUCTIONS,
        s::INSTALLATION,
        s::UNKNOWN,
        s::DISCOVERED_TOOLS,
        s::TEST,
        s::CONFIGURE,
        s::DISABLE,
        s::ENABLE,
        s::UPDATE,
        s::UNINSTALL,
        s::SOURCE,
        s::REPOSITORY,
        s::CLOSE,
        s::INSTALL,
        s::CANCEL,
        s::SAVE,
        s::MANAGE,
        s::SAVED,
        s::WILL_BE_REMOVED,
        s::LEAVE_BLANK,
        s::SCOPE,
        s::GLOBAL,
        s::PROJECT,
        s::AGENT_SPECIFIC,
        s::PROJECTS,
        s::NO_PROJECTS,
        s::AGENTS,
        s::NO_AGENTS,
        s::COULD_NOT_LOAD,
        s::ACTION_FAILED,
        s::OPERATION_INCOMPLETE,
        s::FILL_CREDENTIALS,
        s::RESOURCE_UPDATED,
        s::ASSIGNMENT_SAVED,
        s::INSTALLED_TOAST,
        s::ENABLED,
        s::DISABLED,
        s::COULD_NOT_CHANGE_STATUS,
        s::CONNECTION_TEST,
        s::COMPLETED,
        s::CONNECTION_TEST_FAILED,
        s::UPDATED,
        s::UPDATE_FAILED,
        s::UNINSTALLED,
        s::UNINSTALL_FAILED,
        s::COULD_NOT_UPDATE_TOOL,
        s::NOT_IN_CATALOG,
        s::DEPS_INSTALLED,
        s::DEPS_INSTALLED_DESC,
        s::CONNECTED,
        s::NEEDS_SETUP,
        s::ERROR,
    ];
    for value in all {
        assert!(
            page.contains(value) || card.contains(value) || logic.contains(value),
            "missing web string: {value}"
        );
    }
    for template in [
        "Tag: {tag}",
        "{count, plural, one {{count} harness} other {{count} harnesses}}",
        "{count, plural, one {{count} project} other {{count} projects}}",
        "{count, plural, one {{count} agent} other {{count} agents}}",
        "Install {name}",
        "Configure {name}",
        "Uninstall \"{name}\"?",
        "Assignment and configuration were saved on {machine}.",
        "{name} is now available on {machine}.",
        "Select at least one {scope}.",
        "Authentication: {methods}",
        "Capabilities: {capabilities}",
        "Transport: {transport}",
        "Command: {command}",
        "Format: {format}",
        "Environments: {environments}",
        "Dependencies: {dependencies}",
        "Role: {role}",
        "Recommended tools: {tools}",
        "Recommended model: {model}",
        "Recommended harness: {harness}",
        "Execution behavior: {behavior}",
        "Installed {date}",
        "Version: {version}",
        "Scope: {scope}",
        "Updated: {date}",
        "Account: {account}",
        "Remove {label}",
        "Keep {label}",
        "{count, plural, one {{count} dependency was not installed} other {{count} dependencies were not installed}}",
        "{label}: {error}",
    ] {
        assert!(
            page.contains(template) || card.contains(template) || logic.contains(template),
            "missing template: {template}"
        );
    }
    assert_eq!(s::tag_value("demo"), "Tag: demo");
    assert_eq!(s::count_harnesses(1), "1 harness");
    assert_eq!(s::count_harnesses(2), "2 harnesses");
    assert_eq!(s::count_projects(1), "1 project");
    assert_eq!(s::count_agents(2), "2 agents");
    assert_eq!(s::install_name("X"), "Install X");
    assert_eq!(s::configure_name("X"), "Configure X");
    assert_eq!(s::uninstall_confirm("X"), "Uninstall \"X\"?");
    assert_eq!(s::available_on("X", None), "X is now available.");
    assert_eq!(s::available_on("X", Some("M")), "X is now available on M.");
    assert_eq!(
        s::saved_on("M"),
        "Assignment and configuration were saved on M."
    );
    assert_eq!(s::select_scope("project"), "Select at least one project.");
    assert_eq!(s::auth_methods("token"), "Authentication: token");
    assert_eq!(s::transport("stdio"), "Transport: stdio");
    assert_eq!(s::dependency_failed(1), "1 dependency was not installed");
    assert_eq!(s::dependency_failed(2), "2 dependencies were not installed");
    assert_eq!(s::dependency_error("A", "bad"), "A: bad");
}

#[test]
fn recorded_fixture_has_no_secrets_or_real_paths() {
    let raw = include_str!("fixture.json");
    for forbidden in [
        "sk-", "ghp_", "Bearer ", "password", "secret", "C:\\\\", "/home/", "/Users/", "token=",
    ] {
        assert!(
            !raw.to_lowercase().contains(&forbidden.to_lowercase()),
            "fixture contains {forbidden}"
        );
    }
    for value in [
        "\"id\": \"demo/integration\"",
        "\"category\": \"agent-template\"",
        "\"updateAvailable\": true",
        "\"provider-demo\"",
        "https://docs.example.test/integration",
    ] {
        assert!(raw.contains(value), "fixture missing {value}");
    }
    assert_eq!(items().len(), 4);
    assert_eq!(installed_items(&items()).len(), 2);
    assert_eq!(update_items(&items()).len(), 1);
}

#[test]
fn filtering_sorting_tags_and_suggestions_copy_marketplace_logic() {
    let all = items();
    assert_eq!(all_tags(&all), vec!["demo", "docs", "service"]);
    let ids = |rows: Vec<MarketplaceItem>| rows.into_iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(
        ids(filter_marketplace_items(
            &all,
            &FilterOptions {
                category: Some(Category::Skill),
                ..FilterOptions::default()
            }
        )),
        vec!["demo/skill"]
    );
    assert_eq!(
        ids(filter_marketplace_items(
            &all,
            &FilterOptions {
                installed_only: true,
                ..FilterOptions::default()
            }
        )),
        vec!["demo/mcp", "demo/skill"]
    );
    assert_eq!(
        ids(filter_marketplace_items(
            &all,
            &FilterOptions {
                updates_only: true,
                ..FilterOptions::default()
            }
        )),
        vec!["demo/skill"]
    );
    assert_eq!(
        ids(filter_marketplace_items(
            &all,
            &FilterOptions {
                tag: Some("service".into()),
                ..FilterOptions::default()
            }
        )),
        vec!["demo/integration"]
    );
    assert_eq!(
        ids(filter_marketplace_items(
            &all,
            &FilterOptions {
                query: "  integration ".into(),
                ..FilterOptions::default()
            }
        )),
        vec!["demo/integration"]
    );
    assert!(
        filter_marketplace_items(
            &all,
            &FilterOptions {
                query: "claude code".into(),
                ..FilterOptions::default()
            }
        )
        .is_empty(),
        "harness names are not in the haystack"
    );
}

#[test]
fn sorting_uses_name_publisher_recent_and_recommended_order() {
    let all = items();
    let names = filter_marketplace_items(
        &all,
        &FilterOptions {
            sort: Some(Sort::Name),
            ..FilterOptions::default()
        },
    )
    .into_iter()
    .map(|item| item.name)
    .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![
            "Demo Integration",
            "Demo MCP",
            "Demo Skill",
            "Demo Template"
        ]
    );
    let publisher = filter_marketplace_items(
        &all,
        &FilterOptions {
            sort: Some(Sort::Publisher),
            ..FilterOptions::default()
        },
    )
    .into_iter()
    .map(|item| item.name)
    .collect::<Vec<_>>();
    assert_eq!(
        publisher,
        vec![
            "Demo Integration",
            "Demo MCP",
            "Demo Skill",
            "Demo Template"
        ]
    );
    let recent = filter_marketplace_items(
        &all,
        &FilterOptions {
            sort: Some(Sort::Recent),
            ..FilterOptions::default()
        },
    )
    .into_iter()
    .map(|item| item.id)
    .collect::<Vec<_>>();
    assert_eq!(
        recent,
        vec![
            "demo/template",
            "demo/integration",
            "demo/mcp",
            "demo/skill"
        ]
    );
    let recommended = filter_marketplace_items(&all, &FilterOptions::default())
        .into_iter()
        .map(|item| item.id)
        .collect::<Vec<_>>();
    assert_eq!(
        recommended,
        vec![
            "demo/integration",
            "demo/mcp",
            "demo/template",
            "demo/skill"
        ]
    );
    let mut no_date = integration();
    no_date.updated_at = None;
    let recent_missing = filter_marketplace_items(
        &[no_date, integration()],
        &FilterOptions {
            sort: Some(Sort::Recent),
            ..FilterOptions::default()
        },
    );
    assert_eq!(recent_missing[0].name, "Demo Integration");
}

#[test]
fn suggestions_reach_and_dependencies_follow_the_logic_rules() {
    let mut all = items();
    let mut exact = integration();
    exact.id = "demo/exact".into();
    exact.name = "demo".into();
    all.push(exact);
    let mut tagged = integration();
    tagged.id = "demo/tagged".into();
    tagged.name = "Other".into();
    tagged.tags = vec!["demotag".into()];
    all.push(tagged);
    let mut summary = integration();
    summary.id = "demo/summary".into();
    summary.name = "Another".into();
    summary.tags.clear();
    summary.summary = "Has demo inside".into();
    all.push(summary);
    assert!(
        search_suggestions(&all, "d", 7).is_empty(),
        "fewer than two characters"
    );
    let suggestions = search_suggestions(&all, "dem", 7);
    assert_eq!(suggestions[0].name, "demo", "prefix beats contains");
    let names: Vec<&str> = suggestions.iter().map(|item| item.name.as_str()).collect();
    assert!(names.contains(&"Demo Integration"));
    assert!(names.contains(&"Other"));
    assert!(
        names.iter().position(|n| *n == "Other").unwrap()
            < names.iter().position(|n| *n == "Another").unwrap()
    );
    assert_eq!(search_suggestions(&all, "dem", 2).len(), 2);
    let reach = marketplace_reach(&mcp_item());
    assert_eq!(reach.0, 3);
    assert_eq!(reach.1, "Claude Code, Codex, Cursor");
    let template = template_item(false);
    let deps = agent_template_dependencies(&template, &all);
    assert_eq!(deps.len(), 2);
    assert!(
        deps.iter().all(|dep| dep.installed),
        "fixture skill and MCP are installed"
    );
    assert!(missing_agent_template_dependencies(&template, &all).is_empty());
    let missing = template_item(true);
    let m = missing_agent_template_dependencies(&missing, &all);
    assert_eq!(m.len(), 1, "the MCP server is installed");
    assert_eq!(
        m[0].label, "missing/skill",
        "missing catalog ids keep their id as label"
    );
    assert!(!m[0].installed);
    let ok = dependency_install_toast(&[("A".into(), None)]);
    assert!(
        !ok.error
            && ok.title == s::DEPS_INSTALLED
            && ok.description.as_deref() == Some(s::DEPS_INSTALLED_DESC)
    );
    let bad =
        dependency_install_toast(&[("A".into(), None), ("B".into(), Some("no access".into()))]);
    assert!(bad.error);
    assert_eq!(bad.title, "1 dependency was not installed");
    assert_eq!(bad.description.as_deref(), Some("B: no access"));
}

#[test]
fn install_dialog_state_and_validation_copy_the_logic() {
    let item = integration();
    let mut dialog = create_install_dialog(&item);
    assert_eq!(
        dialog.scope,
        InstallScope::Global,
        "integration scope is forced global"
    );
    assert!(dialog.project_ids.is_empty() && dialog.agent_ids.is_empty());
    assert!(
        !can_submit_install(Some(&dialog), true, &item.credential_fields, item.category),
        "required token missing"
    );
    assert_eq!(
        missing_required_credentials(&item.credential_fields, &dialog.credentials),
        vec!["token"]
    );
    dialog.credentials.insert("token".into(), "  ".into());
    assert!(
        !can_submit_install(Some(&dialog), true, &item.credential_fields, item.category),
        "blank value is not filled"
    );
    dialog
        .credentials
        .insert("token".into(), "demo-value".into());
    assert!(can_submit_install(
        Some(&dialog),
        true,
        &item.credential_fields,
        item.category
    ));
    assert!(
        !can_submit_install(Some(&dialog), false, &item.credential_fields, item.category),
        "no operate permission"
    );
    dialog.submitting = true;
    assert!(!can_submit_install(
        Some(&dialog),
        true,
        &item.credential_fields,
        item.category
    ));
    dialog.submitting = false;
    let busy =
        set_install_dialog_busy(Some(dialog.clone()), "other/item", true, Some("err".into()));
    assert!(!busy.as_ref().unwrap().submitting);
    let busy = set_install_dialog_busy(
        Some(dialog.clone()),
        &item.id,
        true,
        Some("saved error".into()),
    )
    .unwrap();
    assert!(busy.submitting);
    assert_eq!(busy.error.as_deref(), Some("saved error"));
    let cleared = toggle_cleared_credential_key(Some(dialog.clone()), "token").unwrap();
    assert!(cleared.cleared_credential_keys.contains("token"));
    let uncleared = toggle_cleared_credential_key(Some(cleared), "token").unwrap();
    assert!(uncleared.cleared_credential_keys.is_empty());
    assert!(finish_install_dialog(Some(dialog.clone()), &item.id).is_none());
    assert!(finish_install_dialog(Some(dialog.clone()), "other").is_some());
    let mcp = mcp_item();
    assert!(!has_valid_scope_selection(InstallScope::Project, &[], &[]));
    assert!(has_valid_scope_selection(
        InstallScope::Project,
        &["p".into()],
        &[]
    ));
    assert!(!has_valid_scope_selection(InstallScope::Agent, &[], &[]));
    assert!(has_valid_scope_selection(
        InstallScope::Agent,
        &[],
        &["a".into()]
    ));
    assert!(has_valid_scope_selection(InstallScope::Global, &[], &[]));
    let mut scoped = create_install_dialog(&mcp);
    scoped.scope = InstallScope::Project;
    assert!(
        !can_submit_install(Some(&scoped), true, &[], mcp.category),
        "project scope needs a project"
    );
    assert_eq!(scoped.project_ids, Vec::<String>::new());
    scoped.project_ids.push("project-demo".into());
    assert!(can_submit_install(Some(&scoped), true, &[], mcp.category));
    assert!(marketplace_scope_applies(&mcp));
    assert!(!marketplace_scope_applies(&item));
    assert!(marketplace_scope_enforced(Category::Skill));
    assert!(!marketplace_scope_enforced(Category::Integration));
    let mut with_key = mcp.clone();
    with_key
        .installation
        .as_mut()
        .unwrap()
        .configured_credential_keys = vec!["DEMO_TOKEN".into()];
    assert_eq!(configured_credential_keys_of(&with_key), vec!["DEMO_TOKEN"]);
    let busy_set = with_item_busy(&HashSet::new(), "a", true);
    assert!(busy_set.contains("a"));
    let busy_set = with_item_busy(&busy_set, "a", false);
    assert!(busy_set.is_empty());
}

#[test]
fn installations_scopes_environments_and_status_copy_the_logic() {
    let all = items();
    let global = installed_marketplace_items(&all, Category::Mcp, &AssignmentScope::default());
    assert_eq!(global.len(), 1, "enabled global MCP applies everywhere");
    let project_scope = AssignmentScope {
        project_id: Some("project-demo".into()),
        agent_id: None,
    };
    let skill = installed_marketplace_items(&all, Category::Skill, &project_scope);
    assert_eq!(skill.len(), 1);
    assert!(
        installed_marketplace_items(&all, Category::Skill, &AssignmentScope::default()).is_empty(),
        "project install needs its project"
    );
    let mut disabled = mcp_item();
    disabled.installation.as_mut().unwrap().enabled = false;
    assert!(
        installed_marketplace_items(
            &[disabled.clone()],
            Category::Mcp,
            &AssignmentScope::default()
        )
        .is_empty()
    );
    let mut agent = disabled;
    agent.category = Category::Skill;
    agent.installation = Some(installation(
        InstallScope::Agent,
        Health::Connected,
        true,
        false,
    ));
    assert!(
        installed_marketplace_items(
            &[agent.clone()],
            Category::Skill,
            &AssignmentScope::default()
        )
        .is_empty()
    );
    assert_eq!(
        installed_marketplace_items(
            &[agent],
            Category::Skill,
            &AssignmentScope {
                project_id: None,
                agent_id: Some("provider-demo".into())
            }
        )
        .len(),
        1
    );
    assert_eq!(skill_update_item(&all, "SKILL").unwrap().id, "demo/skill");
    assert!(skill_update_item(&all, "mcp").is_none());
    assert_eq!(
        resolve_marketplace_environment_id(&["a".into(), "b".into()], Some("b"), Some("a"), None)
            .as_deref(),
        Some("b")
    );
    assert_eq!(
        resolve_marketplace_environment_id(
            &["a".into(), "b".into()],
            Some("gone"),
            Some("a"),
            Some("b")
        )
        .as_deref(),
        Some("a")
    );
    assert_eq!(
        resolve_marketplace_environment_id(&["a".into(), "b".into()], None, None, Some("b"))
            .as_deref(),
        Some("b")
    );
    assert_eq!(
        resolve_marketplace_environment_id(&["a".into()], None, None, None).as_deref(),
        Some("a")
    );
    assert_eq!(
        resolve_marketplace_environment_id(&[], None, None, None),
        None
    );
    let projects = vec![
        ("p1".into(), "One".into(), "env-demo".into()),
        ("p2".into(), "Two".into(), "env-other".into()),
    ];
    assert_eq!(
        marketplace_project_options(&projects, Some("env-demo")),
        vec![("p1".into(), "One".into())]
    );
    assert!(marketplace_project_options(&projects, None).is_empty());
    let mut providers = HashMap::new();
    providers.insert(
        "env-demo".into(),
        vec![
            ("id-empty".into(), Some("  ".into())),
            ("id-name".into(), Some(" Display ".into())),
        ],
    );
    assert_eq!(
        marketplace_agent_options(&providers, Some("env-demo")),
        vec![
            ("id-empty".into(), "id-empty".into()),
            ("id-name".into(), "Display".into())
        ]
    );
    assert!(marketplace_agent_options(&providers, None).is_empty());
    let check = |inst: Installation| status_label(&inst);
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::Ready,
            false,
            false
        )),
        s::DISABLED
    );
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::Connected,
            true,
            false
        )),
        s::CONNECTED
    );
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::NeedsSetup,
            true,
            false
        )),
        s::NEEDS_SETUP
    );
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::Error,
            true,
            false
        )),
        s::ERROR
    );
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::Disabled,
            true,
            false
        )),
        s::DISABLED
    );
    assert_eq!(
        check(installation(
            InstallScope::Global,
            Health::Unknown,
            true,
            false
        )),
        s::INSTALLED
    );
    assert_eq!(
        installed_scope_label(&installation(
            InstallScope::Global,
            Health::Ready,
            true,
            false
        )),
        s::GLOBAL
    );
    assert_eq!(
        installed_scope_label(&installation(
            InstallScope::Project,
            Health::Ready,
            true,
            false
        )),
        "1 project"
    );
    assert_eq!(
        installed_scope_label(&installation(
            InstallScope::Agent,
            Health::Ready,
            true,
            false
        )),
        "1 agent"
    );
    let mut empty_scope = installation(InstallScope::Project, Health::Ready, true, false);
    empty_scope.project_ids.clear();
    assert_eq!(installed_scope_label(&empty_scope), s::PROJECT);
    assert_eq!(
        category_of(Section::AgentTemplate),
        Some(Category::AgentTemplate)
    );
    assert_eq!(category_of(Section::Installed), None);
    assert_eq!(
        Category::from_value("integration"),
        Some(Category::Integration)
    );
    assert_eq!(marketplace_item_slug("acme:skill"), "skill");
}

#[test]
fn loading_failed_denied_disconnected_and_empty_states() {
    let loading = ScreenState::loading();
    let lv = super::view(&loading, &Theme::dark(), 600.0, 0);
    assert!(lv.loading && lv.cards.is_empty() && lv.unavailable.is_none() && lv.empty.is_none());
    let mut failed = ready();
    failed.catalog = CatalogLoad::Failed("Could not load the marketplace.".into());
    let fv = super::view(&failed, &Theme::dark(), 600.0, 0);
    assert_eq!(
        fv.unavailable.as_ref().unwrap().0,
        "Could not load the marketplace."
    );
    assert_eq!(fv.unavailable.as_ref().unwrap().1.label, s::TRY_AGAIN);
    assert!(fv.cards.is_empty() && fv.empty.is_none());
    let mut denied = ready();
    denied.connection = Connection::Denied;
    let dv = super::view(&denied, &Theme::dark(), 600.0, 0);
    assert!(dv.denied && dv.cards.is_empty() && !denied.can_operate());
    let mut disconnected = ready();
    disconnected.connection = Connection::Disconnected("Connection lost".into());
    let xv = super::view(&disconnected, &Theme::dark(), 600.0, 0);
    assert_eq!(xv.disconnected.as_deref(), Some("Connection lost"));
    assert!(xv.cards.is_empty());
    let mut empty = ready();
    empty.query = "zzz-no-match".into();
    let ev = super::view(&empty, &Theme::dark(), 600.0, 0);
    assert_eq!(ev.empty, Some((s::NO_RESOURCES, s::NO_RESOURCES_DESC)));
    assert_eq!(ev.total_cards, 0);
    assert_eq!(ev.machine.0, s::INSTALLING_ON);
    assert_eq!(ev.machine.2, "env-demo");
}

#[test]
fn sections_cards_details_and_installed_library_copy_the_page() {
    let state = ready();
    let view = super::view(&state, &Theme::dark(), 900.0, 0);
    assert_eq!(
        view.sidebar.iter().map(|tab| tab.label).collect::<Vec<_>>(),
        vec![
            s::DISCOVER,
            s::INTEGRATIONS,
            s::MCP_SERVERS,
            s::SKILLS,
            s::AGENT_TEMPLATES,
            s::INSTALLED,
            s::UPDATES
        ]
    );
    assert_eq!(view.title, s::DISCOVER);
    assert_eq!(view.description, s::DISCOVER_DESC);
    assert_eq!(view.total_cards, 4);
    assert_eq!(view.cards.len(), 4);
    let integration_card = view
        .cards
        .iter()
        .find(|card| card.id == "demo/integration")
        .unwrap();
    assert_eq!(integration_card.badge, s::INTEGRATIONS);
    assert_eq!(integration_card.manage.label, s::INSTALL);
    assert_eq!(
        integration_card.capabilities,
        vec!["one", "two"],
        "first two capabilities only"
    );
    assert_eq!(integration_card.reach_count, 2);
    assert_eq!(integration_card.reach_label, "Claude Code, Codex");
    assert_eq!(integration_card.uninstall, None);
    let skill_card = view
        .cards
        .iter()
        .find(|card| card.id == "demo/skill")
        .unwrap();
    assert_eq!(skill_card.badge, s::INSTALLED);
    assert_eq!(skill_card.manage.label, s::MANAGE);
    assert!(skill_card.uninstall.is_some());
    assert!(!view.library_section);
    let mut sections = state.clone();
    sections.section = Section::Installed;
    let iv = super::view(&sections, &Theme::dark(), 900.0, 0);
    assert_eq!(iv.title, s::INSTALLED);
    assert_eq!(iv.description, s::INSTALLED_DESC);
    assert_eq!(iv.total_cards, 2);
    assert!(iv.library_section);
    let mut updates = state.clone();
    updates.section = Section::Updates;
    let uv = super::view(&updates, &Theme::dark(), 900.0, 0);
    assert_eq!(uv.title, s::UPDATES);
    assert_eq!(uv.description, s::UPDATES_DESC);
    assert_eq!(uv.total_cards, 1);
    assert_eq!(uv.cards[0].id, "demo/skill");
    let mut mcp = state.clone();
    mcp.section = Section::Mcp;
    assert_eq!(super::view(&mcp, &Theme::dark(), 900.0, 0).total_cards, 1);
    // Detail panels for all four categories.
    let mut selected = state.clone();
    selected.selected_id = Some("demo/integration".into());
    let dv = super::view(&selected, &Theme::dark(), 900.0, 0)
        .detail
        .unwrap();
    assert_eq!(dv.name, "Demo Integration");
    assert_eq!(dv.meta, "Demo Publisher · v1.0.0 · 2026-12-20T10:00:00Z");
    assert_eq!(dv.details[0].title, s::INTEGRATION_DETAILS);
    assert_eq!(
        dv.details[0].lines,
        vec!["Authentication: token", "Capabilities: connect, sync"]
    );
    assert_eq!(dv.primary.unwrap().label, s::INSTALL);
    assert_eq!(
        dv.source.as_deref(),
        Some("https://source.example.test/integration")
    );
    assert!(dv.configure.is_none() && dv.test.is_none());
    selected.selected_id = Some("demo/mcp".into());
    let mv = super::view(&selected, &Theme::dark(), 900.0, 0)
        .detail
        .unwrap();
    assert_eq!(mv.details[0].title, s::MCP_DETAILS);
    assert!(mv.details[0].lines.contains(&"Transport: stdio".to_owned()));
    assert!(
        mv.details[0]
            .lines
            .contains(&"Command: demo-mcp".to_owned())
    );
    assert_eq!(mv.details[0].code.as_deref(), Some("demo-mcp --demo"));
    assert_eq!(
        mv.installation.as_ref().unwrap()[0],
        "Installed 2026-12-20T10:00:00Z"
    );
    assert_eq!(mv.tools[0].0, "demo_search");
    assert!(
        mv.toggle_enabled.is_some()
            && mv.test.is_some()
            && mv.configure.is_some()
            && mv.uninstall.is_some()
    );
    selected.selected_id = Some("demo/skill".into());
    let sv = super::view(&selected, &Theme::dark(), 900.0, 0)
        .detail
        .unwrap();
    assert_eq!(sv.details[0].title, s::SKILL_DETAILS);
    assert!(sv.details[0].lines[0].contains("Format: markdown"));
    assert_eq!(sv.details[0].code.as_deref(), Some("SKILL.md"));
    assert!(sv.update.is_some());
    assert!(
        sv.installation
            .as_ref()
            .unwrap()
            .iter()
            .any(|line| line == "Scope: 1 project")
    );
    selected.selected_id = Some("demo/template".into());
    let tv = super::view(&selected, &Theme::dark(), 900.0, 0)
        .detail
        .unwrap();
    assert_eq!(tv.details[0].title, s::AGENT_TEMPLATE_DETAILS);
    assert!(
        tv.details[0]
            .lines
            .contains(&"Role: Demo reviewer".to_owned())
    );
    assert!(
        tv.details[0]
            .lines
            .contains(&"Recommended model: Any compatible".to_owned())
    );
    assert_eq!(
        tv.dependencies,
        vec![("Demo Skill".into(), true), ("Demo MCP".into(), true)]
    );
    assert!(tv.install_missing_deps.is_none());
}

#[test]
fn install_dialog_and_uninstall_prompt_work_through_one_boundary() {
    let mut state = ready();
    let mut rec = recorder();
    apply_ui(
        &mut state,
        UiAction::OpenInstall("demo/integration".into()),
        &mut rec,
    );
    let target = state.install_target().unwrap();
    assert_eq!(target.id, "demo/integration");
    let view = super::view(&state, &Theme::dark(), 900.0, 0);
    let dialog = view.install_dialog.unwrap();
    assert_eq!(dialog.title, "Install Demo Integration");
    assert_eq!(dialog.summary, target.summary);
    assert_eq!(dialog.credential_fields[0].label, "Token");
    assert_eq!(dialog.credential_fields[0].remove_label, "Remove Token");
    assert_eq!(dialog.credential_fields[0].keep_label, "Keep Token");
    assert!(!dialog.show_scope, "integration has no scope picker");
    assert_eq!(dialog.submit.label, s::INSTALL);
    assert!(dialog.submit.disabled);
    apply_ui(&mut state, UiAction::SubmitInstall, &mut rec);
    assert_eq!(
        state.install_dialog.as_ref().unwrap().error.as_deref(),
        Some(s::FILL_CREDENTIALS)
    );
    assert!(
        rec.calls.borrow().is_empty(),
        "invalid submit never calls the server"
    );
    apply_ui(
        &mut state,
        UiAction::SetCredential("token".into(), "demo-value".into()),
        &mut rec,
    );
    assert!(state.can_submit_dialog());
    apply_ui(&mut state, UiAction::SubmitInstall, &mut rec);
    assert_eq!(rec.calls.borrow().len(), 1);
    assert!(rec.calls.borrow()[0].starts_with("install:Install"));
    assert!(state.install_dialog.as_ref().unwrap().submitting);
    apply_result(
        &mut state,
        "demo/integration",
        OperationResult::Saved { machine: None },
    );
    assert!(state.install_dialog.is_none() && state.install_target_id.is_none());
    assert_eq!(state.toast.as_ref().unwrap().title, s::INSTALLED_TOAST);
    assert_eq!(
        state.toast.as_ref().unwrap().description.as_deref(),
        Some("Demo Integration is now available.")
    );
    // Configure existing MCP with project scope validation and project/agent options.
    apply_ui(
        &mut state,
        UiAction::OpenInstall("demo/mcp".into()),
        &mut rec,
    );
    let mv = super::view(&state, &Theme::dark(), 900.0, 0)
        .install_dialog
        .unwrap();
    assert_eq!(mv.title, "Configure Demo MCP");
    assert_eq!(mv.submit.label, s::SAVE);
    assert!(mv.show_scope);
    assert_eq!(mv.scope.as_ref().unwrap().0, s::SCOPE);
    apply_ui(
        &mut state,
        UiAction::SetDialogScope(InstallScope::Project),
        &mut rec,
    );
    let mv = super::view(&state, &Theme::dark(), 900.0, 0)
        .install_dialog
        .unwrap();
    assert_eq!(
        mv.projects,
        vec![("project-demo".into(), "Demo Project".into(), false)]
    );
    assert!(mv.submit.disabled);
    apply_ui(&mut state, UiAction::SubmitInstall, &mut rec);
    assert_eq!(
        state.install_dialog.as_ref().unwrap().error.as_deref(),
        Some("Select at least one project.")
    );
    apply_ui(
        &mut state,
        UiAction::ToggleProject("project-demo".into()),
        &mut rec,
    );
    assert!(state.can_submit_dialog());
    apply_ui(
        &mut state,
        UiAction::SetDialogScope(InstallScope::Agent),
        &mut rec,
    );
    let mv = super::view(&state, &Theme::dark(), 900.0, 0)
        .install_dialog
        .unwrap();
    assert_eq!(
        mv.agents,
        vec![("provider-demo".into(), "Demo Provider".into(), false)]
    );
    apply_ui(
        &mut state,
        UiAction::ToggleAgent("provider-demo".into()),
        &mut rec,
    );
    apply_ui(&mut state, UiAction::SubmitInstall, &mut rec);
    assert!(
        rec.calls
            .borrow()
            .last()
            .unwrap()
            .starts_with("configure:Configure")
    );
    apply_ui(&mut state, UiAction::CloseInstall, &mut rec);
    assert!(state.install_dialog.is_none());
    // Uninstall confirm and prompt copy.
    open_uninstall(&mut state, "demo/mcp");
    let prompt = super::view(&state, &Theme::dark(), 900.0, 0)
        .uninstall_prompt
        .unwrap();
    assert_eq!(prompt.0, "Uninstall \"Demo MCP\"?");
    apply_ui(&mut state, UiAction::ConfirmUninstall, &mut rec);
    assert!(rec.calls.borrow().last().unwrap() == "uninstall:demo/mcp");
    assert!(state.pending_uninstall.is_none());
    open_uninstall(&mut state, "demo/integration");
    assert!(
        state.pending_uninstall.is_none(),
        "not installed has no uninstall prompt"
    );
    // Missing dependency button.
    let mut missing = ready();
    missing.selected_id = Some("demo/template".into());
    for item in &mut missing.items {
        if item.id == "demo/template" {
            item.agent_template.as_mut().unwrap().recommended_skill_ids =
                vec!["missing/skill".into()];
        }
    }
    let before = rec.calls.borrow().len();
    apply_ui(&mut missing, UiAction::InstallMissingDependencies, &mut rec);
    assert_eq!(
        rec.calls.borrow()[before],
        "deps:demo/template:missing/skill"
    );
}

#[test]
fn all_mutations_go_through_dispatch_and_permission_gate() {
    let state = ready();
    let mut rec = recorder();
    assert!(dispatch(&state, Mutation::Reload, &mut rec));
    assert!(dispatch(
        &state,
        Mutation::SelectEnvironment("env-demo".into()),
        &mut rec
    ));
    assert!(dispatch(
        &state,
        Mutation::SetEnabled {
            item_id: "demo/mcp".into(),
            enabled: false
        },
        &mut rec
    ));
    assert!(dispatch(
        &state,
        Mutation::Test {
            item_id: "demo/mcp".into()
        },
        &mut rec
    ));
    assert!(dispatch(
        &state,
        Mutation::Update {
            item_id: "demo/skill".into()
        },
        &mut rec
    ));
    assert!(dispatch(
        &state,
        Mutation::SetToolEnabled {
            item_id: "demo/mcp".into(),
            tool: "demo_search".into(),
            enabled: false
        },
        &mut rec
    ));
    assert!(dispatch(
        &state,
        Mutation::Uninstall {
            item_id: "demo/mcp".into()
        },
        &mut rec
    ));
    assert_eq!(
        *rec.calls.borrow(),
        vec![
            "reload",
            "env:env-demo",
            "enabled:demo/mcp:false",
            "test:demo/mcp",
            "update:demo/skill",
            "tool:demo/mcp:demo_search:false",
            "uninstall:demo/mcp"
        ]
    );
    let mut denied = ready();
    denied.connection = Connection::Denied;
    let before = rec.calls.borrow().len();
    for mutation in [
        Mutation::SetEnabled {
            item_id: "demo/mcp".into(),
            enabled: true,
        },
        Mutation::Test {
            item_id: "demo/mcp".into(),
        },
        Mutation::Update {
            item_id: "demo/skill".into(),
        },
        Mutation::Uninstall {
            item_id: "demo/mcp".into(),
        },
        Mutation::InstallDependencies {
            item_id: "demo/template".into(),
            dependency_ids: vec!["x".into()],
        },
    ] {
        assert!(!dispatch(&denied, mutation, &mut rec));
    }
    assert_eq!(
        rec.calls.borrow().len(),
        before,
        "writes never leave without permission"
    );
    assert!(
        dispatch(&denied, Mutation::Reload, &mut rec),
        "reload still allowed for retry"
    );
    apply_ui(
        &mut denied,
        UiAction::OpenInstall("demo/integration".into()),
        &mut rec,
    );
    assert!(denied.install_dialog.is_none());
    apply_ui(&mut denied, UiAction::SetSection(Section::Mcp), &mut rec);
    assert_eq!(denied.section, Section::Mcp);
}

#[test]
fn search_tags_sort_suggestions_and_toasts_copy_page_behaviour() {
    let mut state = ready();
    let mut rec = recorder();
    let v = super::view(&state, &Theme::dark(), 900.0, 0);
    assert_eq!(v.search_placeholder, s::SEARCH_MARKETPLACE);
    assert_eq!(v.sort.1, s::RECOMMENDED);
    assert_eq!(
        v.sort.0,
        vec![s::RECOMMENDED, s::RECENTLY_UPDATED, s::NAME, s::PUBLISHER]
    );
    assert_eq!(
        v.tags,
        vec![
            ("demo".into(), false),
            ("docs".into(), false),
            ("service".into(), false)
        ]
    );
    assert!(v.clear_tag.is_none());
    apply_ui(&mut state, UiAction::SetQuery("dem".into()), &mut rec);
    let v = super::view(&state, &Theme::dark(), 900.0, 0);
    assert_eq!(v.suggestions.len(), 4);
    assert_eq!(v.cards.len(), 4);
    apply_ui(&mut state, UiAction::SetQuery("x".into()), &mut rec);
    assert!(
        super::view(&state, &Theme::dark(), 900.0, 0)
            .suggestions
            .is_empty(),
        "one character offers no suggestions"
    );
    apply_ui(&mut state, UiAction::SetQuery(String::new()), &mut rec);
    apply_ui(
        &mut state,
        UiAction::SetTag(Some("service".into())),
        &mut rec,
    );
    let v = super::view(&state, &Theme::dark(), 900.0, 0);
    assert_eq!(v.tag.as_ref().unwrap().0, "Tag: service");
    assert_eq!(
        v.clear_tag.as_ref().unwrap().aria_label.as_deref(),
        Some(s::CLEAR_TAG)
    );
    assert_eq!(v.total_cards, 1);
    assert!(v.tags.iter().find(|(tag, _)| tag == "service").unwrap().1);
    apply_ui(&mut state, UiAction::SetSort(Sort::Name), &mut rec);
    apply_ui(&mut state, UiAction::SetTag(None), &mut rec);
    let v = super::view(&state, &Theme::dark(), 900.0, 0);
    assert_eq!(v.sort.1, s::NAME);
    assert_eq!(v.total_cards, 4);
    apply_ui(
        &mut state,
        UiAction::OpenInstall("demo/integration".into()),
        &mut rec,
    );
    apply_ui(
        &mut state,
        UiAction::SetCredential("token".into(), "remembered-value".into()),
        &mut rec,
    );
    apply_ui(&mut state, UiAction::SubmitInstall, &mut rec);
    apply_result(
        &mut state,
        "demo/integration",
        OperationResult::Saved {
            machine: Some("Demo Machine".into()),
        },
    );
    assert_eq!(
        state.toast.as_ref().unwrap().description.as_deref(),
        Some("Demo Integration is now available on Demo Machine.")
    );
    apply_result(&mut state, "demo/mcp", OperationResult::Enabled(false));
    assert_eq!(state.toast.as_ref().unwrap().title, s::DISABLED);
    apply_result(
        &mut state,
        "demo/mcp",
        OperationResult::Tested {
            ok: true,
            message: None,
        },
    );
    assert_eq!(
        state.toast.as_ref().unwrap().description.as_deref(),
        Some(s::COMPLETED)
    );
    apply_result(&mut state, "demo/skill", OperationResult::Updated);
    assert_eq!(state.toast.as_ref().unwrap().title, s::UPDATED);
    apply_result(&mut state, "demo/mcp", OperationResult::Uninstalled);
    assert_eq!(state.toast.as_ref().unwrap().title, s::UNINSTALLED);
    apply_result(
        &mut state,
        "demo/mcp",
        OperationResult::Failed {
            title: s::UPDATE_FAILED.into(),
            detail: None,
        },
    );
    assert!(state.toast.as_ref().unwrap().error);
    assert_eq!(
        state.toast.as_ref().unwrap().description.as_deref(),
        Some(s::OPERATION_INCOMPLETE)
    );
}

#[test]
fn keyboard_alone_navigates_cards_sections_and_dialogs() {
    let mut state = ready();
    let mut rec = recorder();
    assert_eq!(handle_key(&state, "ArrowRight"), Some(Intent::FocusCard(1)));
    assert_eq!(handle_key(&state, "ArrowLeft"), Some(Intent::FocusCard(0)));
    assert_eq!(handle_key(&state, "Tab"), Some(Intent::NextSection));
    assert_eq!(handle_key(&state, "Shift+Tab"), Some(Intent::PrevSection));
    assert_eq!(handle_key(&state, "Enter"), Some(Intent::OpenFocused));
    assert_eq!(handle_key(&state, "i"), Some(Intent::InstallFocused));
    assert_eq!(handle_key(&state, "Escape"), Some(Intent::Close));
    let open = activate_intent(&mut state, Intent::OpenFocused, &mut rec).unwrap();
    assert_eq!(open, UiAction::OpenItem("demo/integration".into()));
    assert_eq!(state.selected_id.as_deref(), Some("demo/integration"));
    assert_eq!(
        handle_key(&state, "Enter"),
        None,
        "detail replaces card activation"
    );
    activate_intent(&mut state, Intent::Close, &mut rec);
    assert!(state.selected_id.is_none());
    let install = activate_intent(&mut state, Intent::InstallFocused, &mut rec).unwrap();
    assert_eq!(install, UiAction::OpenInstall("demo/integration".into()));
    assert!(state.install_dialog.is_some());
    activate_intent(&mut state, Intent::Close, &mut rec);
    assert!(state.install_dialog.is_none());
    activate_intent(&mut state, Intent::NextSection, &mut rec);
    assert_eq!(state.section, Section::Integration);
    activate_intent(&mut state, Intent::PrevSection, &mut rec);
    assert_eq!(state.section, Section::Discover);
    let mut failed = ScreenState::loading();
    failed.catalog = CatalogLoad::Failed("Could not load the marketplace.".into());
    assert_eq!(handle_key(&failed, "r"), Some(Intent::Reload));
    activate_intent(&mut failed, Intent::Reload, &mut rec);
    assert_eq!(rec.calls.borrow().last().unwrap(), "reload");
    let empty = ready();
    let mut empty = empty;
    empty.query = "zzz".into();
    assert_eq!(handle_key(&empty, "Enter"), None);
    assert_eq!(handle_key(&empty, "i"), None);
}

#[test]
fn long_card_lists_draw_only_the_visible_window_and_stay_pure() {
    let mut state = ready();
    state.items = (0..100)
        .map(|i| {
            let mut item = integration();
            item.id = format!("demo/item-{i}");
            item.name = format!("Item {i:03}");
            item
        })
        .collect();
    state.catalog = CatalogLoad::Ready;
    assert_eq!(state.visible_items().len(), 100);
    let v = super::view(&state, &Theme::dark(), 600.0, 0);
    assert_eq!(v.total_cards, 100);
    assert!(
        v.cards.len() <= 4,
        "only the visible cards are built, got {}",
        v.cards.len()
    );
    let scrolled = super::view(&state, &Theme::dark(), 600.0, 50);
    assert_eq!(scrolled.cards[0].name, "Item 050");
    assert!(scrolled.cards_top > 0.0);
    assert_eq!(ui::visible_range(0, 0, 600.0, 208.0), 0..0);
    assert_eq!(
        super::view(&state, &Theme::dark(), 600.0, 0),
        super::view(&state, &Theme::dark(), 600.0, 0),
        "no timer-driven repaint"
    );
    assert_eq!(
        super::view(&state, &Theme::dark(), 0.0, 0).cards.len(),
        100,
        "zero height means everything for screenshots"
    );
    assert_eq!(
        super::view(&state, &Theme::light(), 600.0, 0).cards,
        super::view(&state, &Theme::dark(), 600.0, 0).cards
    );
    let layout = super::view(&state, &Theme::dark(), 600.0, 0).layout;
    assert_eq!(layout.width, 900.0);
    assert_eq!(layout.columns, 2, "900 px uses the two-column card grid");
    assert_eq!(layout.card_height, 208.0);
    assert!(ui::layout_at(600.0).columns == 1);
    assert!(ui::layout_at(1400.0).columns == 3);
}

#[test]
fn the_servers_snapshot_becomes_the_pages_items() {
    let data: serde_json::Value =
        serde_json::from_str(include_str!("recorded.json")).unwrap_or_default();
    let mut snapshot = data["snapshot"].clone();
    let items = server::items(&snapshot);
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].credential_fields[0].key, "DEMO_TOKEN");
    assert!(items[1].installation.is_none());
    assert!(items[2].installation.is_some());
    assert_eq!(
        server::field_entry(&snapshot, "demo/mcp", "DEMO_TOKEN"),
        (true, Some("token".to_owned()))
    );
    server::apply_test(
        &mut snapshot,
        "demo/skill",
        &serde_json::json!({ "health": "error", "message": "No", "tools": [] }),
    );
    let tested = server::items(&snapshot);
    let installation = tested[2].installation.as_ref().map(|it| it.health);
    assert_eq!(installation, Some(Health::Error));
}

#[test]
fn an_assignment_sends_only_the_ids_of_its_scope() {
    let ids = vec!["one".to_owned()];
    let sent = server::assignment("item", InstallScope::Project, &ids, &ids);
    assert_eq!(sent["projectIds"][0], "one");
    assert_eq!(sent["agentIds"], serde_json::json!([]));
    let credentials = std::collections::HashMap::from([
        ("kept".to_owned(), " value ".to_owned()),
        ("blank".to_owned(), "  ".to_owned()),
    ]);
    let cleared = std::collections::HashSet::from(["old".to_owned()]);
    let entries = server::credential_entries(&credentials, &cleared);
    assert_eq!(
        entries,
        vec![
            serde_json::json!({ "key": "kept", "value": "value" }),
            serde_json::json!({ "key": "old", "value": "" }),
        ]
    );
}

fn with_stats(
    id: &str,
    stars: Option<u64>,
    new_stars: Option<u64>,
    added: &str,
) -> MarketplaceItem {
    let mut item = base_item(id, Category::Mcp);
    item.stats = Some(ItemStats {
        stars,
        new_stars,
        added_at: Some(added.into()),
    });
    item
}

#[test]
fn discover_has_shelves_only_for_what_the_daily_file_says() {
    let ids = |items: &[MarketplaceItem]| -> Vec<String> {
        items.iter().map(|item| item.id.clone()).collect()
    };
    let mut state = ready();
    assert!(state.shelves().is_empty(), "no file, no shelves");

    state.now_ms = 1_798_761_600_000; // 2027-01-01
    state.items = vec![
        with_stats("old-big", Some(900), Some(0), "2026-11-01"),
        with_stats("rising", Some(500), Some(40), "2026-12-30"),
        with_stats("new", Some(700), None, "2026-12-20"),
        with_stats("newest", None, None, "2026-12-31"),
        base_item("plain", Category::Skill),
    ];
    let shelves = state.shelves();
    let shown: Vec<_> = (shelves.iter())
        .map(|(shelf, items)| (*shelf, ids(items)))
        .collect();
    // Each item once, on the first of Trending, New and Popular that has it.
    assert_eq!(
        shown,
        vec![
            (Shelf::Trending, vec!["rising".to_owned()]),
            (Shelf::Popular, vec!["old-big".to_owned()]),
            (Shelf::New, vec!["newest".to_owned(), "new".to_owned()]),
        ]
    );
    assert_eq!(state.visible_items().len(), 5);

    let mut rec = recorder();
    apply_ui(&mut state, UiAction::OpenShelf(Shelf::Popular), &mut rec);
    assert_eq!(ids(&state.visible_items()), ["old-big", "new", "rising"]);
    assert!(state.shelves().is_empty());
    apply_ui(&mut state, UiAction::CloseShelf, &mut rec);
    assert_eq!(state.shelves().len(), 3);
    apply_ui(&mut state, UiAction::SetQuery("new".into()), &mut rec);
    assert!(
        state.shelves().is_empty(),
        "a search shows only its results"
    );
}

#[test]
fn star_counts_are_short_and_never_overstated() {
    assert_eq!(s::stars(1), "1 star");
    assert_eq!(s::stars(999), "999 stars");
    assert_eq!(s::stars(1_000), "1k stars");
    assert_eq!(s::stars(41_799), "41.7k stars");
    assert_eq!(s::stars(123_999), "123k stars");
    assert_eq!(s::new_stars(312), "+312 this week");
}
