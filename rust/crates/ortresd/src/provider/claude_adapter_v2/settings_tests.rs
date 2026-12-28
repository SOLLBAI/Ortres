use pretty_assertions::{assert_eq, assert_ne};
use serde_json::{Value, json};

use super::super::mcp::{
    CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS, ClaudeMcpQueryOverrides,
    claude_effective_query_policy_key, claude_mcp_query_overrides,
};
use super::*;
use ortres_provider::claude_query_options::{
    ClaudeBypassAvailability, ClaudeQueryOptionsInput, CompiledClaudeSelection,
    claude_runtime_query_policy_for_runtime_policy, make_claude_query_options,
};
use ortres_provider::claude_query_runner::claude_resume_history;
use ortres_provider::claude_query_runner_layer::logged_claude_query_options;
use ortres_provider::claude_requests::{
    ClaudeApprovalCallbackOptions, PermissionResultInput, ProviderApprovalDecision,
    claude_approval_presentation, claude_sdk_user_input_answers, claude_user_input_questions,
    permission_result_from_decision,
};
use ortres_provider::server_mcp_session::McpProviderSessionConfig;

fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

// 461 "gives delegated children Claude's subagent prompt cache TTL"
#[test]
fn delegated_children_get_the_subagent_prompt_cache_ttl() {
    let thread =
        |relationship: Value| json!({ "lineage": { "relationshipToParent": relationship } });
    let ttl = |environment: &[(&str, &str)], relationship: Value| {
        let environment = claude_query_environment(
            &pairs(environment),
            &thread(relationship),
            Some("5m"),
            false,
        );
        environment_value(&environment, "CLAUDE_CODE_PROMPT_CACHE_TTL").map(str::to_owned)
    };
    let path = ("PATH", "/bin");
    assert_eq!(ttl(&[path], json!("subagent")).as_deref(), Some("5m"));
    assert_eq!(ttl(&[path], Value::Null), None);
    assert_eq!(ttl(&[path], json!("fork")), None);
    let own = ("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h");
    assert_eq!(ttl(&[path, own], json!("subagent")).as_deref(), Some("1h"));
    assert_eq!(
        claude_query_environment(&pairs(&[path]), &thread(json!("subagent")), None, false),
        pairs(&[path])
    );
}

// 483 "makes a resumed Claude session wait for its MCP servers before the first request"
#[test]
fn a_resumed_session_waits_for_its_mcp_servers() {
    let nonblocking = |environment: &[(&str, &str)], resume: bool| {
        let environment = claude_query_environment(&pairs(environment), &json!({}), None, resume);
        environment_value(&environment, "MCP_CONNECTION_NONBLOCKING").map(str::to_owned)
    };
    assert_eq!(nonblocking(&[], true).as_deref(), Some("0"));
    assert_eq!(nonblocking(&[], false), None);
    let own = ("MCP_CONNECTION_NONBLOCKING", "1");
    assert_eq!(nonblocking(&[own], true).as_deref(), Some("1"));
}

// 499 "pins Claude's auto tool search on through flag settings"
#[test]
fn pins_auto_tool_search_on() {
    for value in ["auto", "auto:10", "auto:99.5", "auto:x", "auto:Infinity"] {
        assert_eq!(
            claude_tool_search_override(Some(value)),
            Some("true"),
            "{value}"
        );
    }
    assert_eq!(claude_tool_search_override(None), None);
    for value in [
        "true",
        "false",
        "auto:0",
        "auto:-5",
        "auto:100",
        "auto:1e2",
        "auto:1_000",
        "auto:1,000",
        "AUTO",
    ] {
        assert_eq!(claude_tool_search_override(Some(value)), None, "{value}");
    }
}

fn session(authorization: &str) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "environment".to_owned(),
        thread_id: "thread".to_owned(),
        provider_session_id: "mcp-session".to_owned(),
        provider_instance_id: "claudeAgent".to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: authorization.to_owned(),
        browser_tools_available: true,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

// 747 "pre-approves only read-only t3-code tools in a read-only sandbox"
#[test]
fn a_read_only_sandbox_pre_approves_only_read_only_tools() {
    let config = session("Bearer test-claude-token");
    let overrides =
        claude_mcp_query_overrides(Some(&config), true, Some(&["Read", "Glob", "Grep"]));
    let mut expected = vec!["Read", "Glob", "Grep"];
    expected.extend(CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS);
    assert_eq!(overrides.allowed_tools.unwrap(), expected);
    assert_eq!(
        Value::Object(overrides.mcp_servers.unwrap()),
        json!({ "t3-code": {
            "type": "http",
            "url": "http://127.0.0.1:43123/mcp",
            "headers": { "Authorization": "Bearer test-claude-token" },
            "timeout": 3_900_000,
        } })
    );
}

// 766 "invalidates live-query reuse when MCP credentials rotate or tracked folders change"
#[test]
fn the_policy_key_follows_credentials_folders_and_the_library() {
    let policy = claude_runtime_query_policy_for_runtime_policy(
        &json!({
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "cwd": "/workspace",
        }),
        ClaudeBypassAvailability {
            bypass_disabled: false,
            auto_disabled: false,
        },
    )
    .unwrap();
    let overrides = |authorization: &str| {
        claude_mcp_query_overrides(Some(&session(authorization)), false, None)
    };
    let ours = overrides("Bearer test-claude-token");
    let key = |overrides: &ClaudeMcpQueryOverrides, path: Option<&str>, skills: Option<&Value>| {
        let workspace = path.map(|path| {
            json!({
                "folders": [{ "name": "api", "path": path, "isGitRepository": true }],
                "extraRoots": [path],
            })
        });
        claude_effective_query_policy_key(&policy, overrides, workspace.as_ref(), skills)
    };
    let initial = key(&ours, None, None);
    assert_ne!(key(&overrides("Bearer rotated"), None, None), initial);
    let api = key(&ours, Some("/repos/api"), None);
    assert_ne!(api, initial);
    assert_ne!(api, key(&ours, Some("/repos/api-moved"), None));
    assert_eq!(api, key(&ours, Some("/repos/api"), None));

    let mut library = ours.clone();
    library.mcp_servers.get_or_insert_default().insert(
        "memory".to_owned(),
        json!({ "type": "stdio", "command": "npx" }),
    );
    assert_ne!(key(&library, None, None), initial);
    let skills = json!([{ "slug": "review" }]);
    assert_ne!(key(&ours, None, Some(&skills)), initial);
    assert_eq!(
        key(&library, None, Some(&skills)),
        key(&library, None, Some(&skills))
    );
}

fn query_options(changes: Value) -> Value {
    let mut input = json!({ "nativeThreadId": "native", "resume": false, "cwd": "/workspace" });
    super::super::test_harness::merge(&mut input, changes);
    let input: ClaudeQueryOptionsInput = serde_json::from_value(input).unwrap();
    let compiled = CompiledClaudeSelection {
        api_model_id: "claude-opus-5-5".to_owned(),
        ..CompiledClaudeSelection::default()
    };
    make_claude_query_options(&input, &compiled).unwrap()
}

fn launched(arguments: &str) -> Value {
    query_options(json!({ "settings": { "launchArgs": arguments } }))
}

// 378 "does not treat operands after -- as SDK flags: %s" (2 cases)
#[test]
fn operands_after_the_separator_are_not_flags() {
    for arguments in [
        "-- --thinking-display omitted",
        "--thinking-display summarized -- --thinking-display omitted",
    ] {
        let options = launched(arguments);
        assert_eq!(
            options["thinking"],
            json!({ "type": "adaptive", "display": "summarized" })
        );
        assert_eq!(options["extraArgs"]["thinking-display"], "summarized");
    }
}

// 393 "folds %s into the SDK permission mode" (3 cases)
#[test]
fn permission_flags_become_the_permission_mode() {
    for (arguments, mode) in [
        ("--permission-mode acceptEdits", "acceptEdits"),
        ("--dangerously-skip-permissions", "bypassPermissions"),
        (
            "--dangerously-skip-permissions --permission-mode plan",
            "plan",
        ),
    ] {
        let options = query_options(json!({
            "permissionMode": "default",
            "settings": { "launchArgs": arguments },
        }));
        assert_eq!(options["permissionMode"], mode);
        for flag in ["permission-mode", "dangerously-skip-permissions"] {
            assert_eq!(options["extraArgs"].get(flag), None, "{arguments}");
        }
    }
}

// 411 "passes the thread's other folders and every --add-dir and --plugin-dir launch directory
// to Claude"
#[test]
fn passes_every_folder_and_plugin_directory() {
    let options = query_options(json!({
        "workspace": {
            "folders": [{ "name": "api", "path": "/repos/api", "isGitRepository": true }],
            "extraRoots": ["/repos/api"],
        },
        "attachmentsDir": "/attachments",
        "settings": { "launchArgs": "--add-dir ../apps ../lib --verbose --add-dir=/shared --plugin-dir ./a --plugin-dir=./b.zip --append-system-prompt \"--plugin-dir=./prompt\"" },
    }));
    assert_eq!(
        options["additionalDirectories"],
        json!([
            "/workspace",
            "/repos/api",
            "/attachments",
            "../apps",
            "../lib",
            "/shared"
        ])
    );
    let append = options["systemPrompt"]["append"].as_str().unwrap();
    assert!(
        append.contains("<workspace_folders>\nThis project spans several folders."),
        "{append}"
    );
    assert!(append.contains("- api (Git repository): /repos/api\n</workspace_folders>"));
    assert_eq!(
        options["plugins"],
        json!([
            { "type": "local", "path": "./a" },
            { "type": "local", "path": "./b.zip" },
        ])
    );
    for flag in ["add-dir", "plugin-dir"] {
        assert_eq!(options["extraArgs"].get(flag), None);
    }
    let bare = launched("--plugin-dir --verbose");
    assert_eq!(bare.get("plugins"), None);
    assert_eq!(bare["extraArgs"].get("plugin-dir"), Some(&Value::Null));
}

// 533 "sends the auto-compact window as the env var Claude Code prefers"
#[test]
fn the_auto_compact_window_is_an_environment_variable() {
    let options = query_options(json!({ "settings": { "autoCompactWindow": "400000" } }));
    assert_eq!(
        options["settings"]["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
        "400000"
    );
}

// 571 "projects AskUserQuestion input with question text as the answer key"
#[test]
fn a_questions_text_is_its_answer_key() {
    let preview = "\n  **Proposed change**\n\n```ts\n\tconst enabled = true;\n```\n  ";
    let question = json!({
        "header": "Approach",
        "question": "Which approach?",
        "options": [
            { "label": "Simple", "description": "Use fewer moving parts", "preview": preview },
            { "label": "Safe", "description": "Keep the current setup" },
        ],
        "multiSelect": true,
    });
    let mut shown = question.clone();
    shown["id"] = json!("Which approach?");
    assert_eq!(
        claude_user_input_questions(&json!({ "questions": [question] })),
        [shown]
    );
    let answers = json!({ "Which approach?": ["Simple", "Safe"], "Deploy now?": "Yes" });
    assert_eq!(
        Value::Object(claude_sdk_user_input_answers(answers.as_object().unwrap())),
        json!({ "Which approach?": "Simple, Safe", "Deploy now?": "Yes" })
    );
}

// 614, 637, 663, 679 and 703: the query policy of a runtime policy
#[test]
fn runtime_policies_choose_the_permission_mode() {
    let read_only = json!(["Read", "Glob", "Grep"]);
    let sandbox = |access: Value| {
        json!({
            "runtimeMode": "full-access",
            "approvalPolicy": "never",
            "sandboxPolicy": { "type": "readOnly", "access": access, "networkAccess": false },
        })
    };
    let never = json!({ "runtimeMode": "full-access", "approvalPolicy": "never" });
    for (policy, bypass_disabled, auto_disabled, expected) in [
        (
            sandbox(json!({ "type": "fullAccess" })),
            false,
            false,
            json!({
                "permissionMode": "dontAsk",
                "tools": read_only,
                "allowedTools": read_only,
                "installPermissionCallback": false,
            }),
        ),
        (
            sandbox(json!({
                "type": "restricted", "includePlatformDefaults": false, "readableRoots": [],
            })),
            false,
            false,
            json!({
                "permissionMode": "dontAsk",
                "tools": read_only,
                "installPermissionCallback": false,
            }),
        ),
        (
            json!({ "runtimeMode": "full-access" }),
            false,
            false,
            json!({
                "permissionMode": "bypassPermissions",
                "allowDangerouslySkipPermissions": true,
                "installPermissionCallback": false,
            }),
        ),
        (
            never.clone(),
            true,
            false,
            json!({ "permissionMode": "auto", "installPermissionCallback": true }),
        ),
        (
            never,
            true,
            true,
            json!({ "permissionMode": "default", "installPermissionCallback": true }),
        ),
        (
            json!({
                "runtimeMode": "approval-required",
                "sandboxPolicy": { "type": "dangerFullAccess" },
            }),
            false,
            false,
            json!({ "permissionMode": "default", "installPermissionCallback": true }),
        ),
    ] {
        let mut runtime = json!({ "interactionMode": "default", "cwd": "/workspace" });
        super::super::test_harness::merge(&mut runtime, policy);
        let availability = ClaudeBypassAvailability {
            bypass_disabled,
            auto_disabled,
        };
        let policy =
            claude_runtime_query_policy_for_runtime_policy(&runtime, availability).unwrap();
        assert_eq!(policy.to_json(), expected);
    }
}

// 888 "injects thread-scoped MCP configuration without logging the credential"
#[test]
fn the_mcp_credential_is_not_logged() {
    let config = session("Bearer secret-claude-token");
    let overrides = claude_mcp_query_overrides(Some(&config), false, Some(&["Read"]));
    let allowed = overrides.allowed_tools.unwrap();
    assert_eq!(allowed, ["Read", "mcp__t3-code__*"]);
    let servers = Value::Object(overrides.mcp_servers.unwrap());
    assert_eq!(
        servers["t3-code"]["headers"]["Authorization"],
        "Bearer secret-claude-token"
    );
    let options = query_options(json!({
        "allowedTools": allowed, "mcpServers": servers, "environment": {},
    }));
    let prompt = &options["systemPrompt"];
    assert_eq!(prompt["type"], "preset");
    assert_eq!(prompt["preset"], "claude_code");
    let append = prompt["append"].as_str().unwrap();
    assert!(append.contains("Use `delegate_task`"));
    assert!(append.contains("call `t3_background_wait`"));
    assert!(!append.contains("## Ortres devices"));
    let logged = logged_claude_query_options(options.as_object().unwrap());
    assert_eq!(logged["hasMcpServers"], true);
    assert!(!logged.to_string().contains("secret-claude-token"));
}

// 947 "logs --settings key names without their values"
#[test]
fn only_the_names_of_settings_are_logged() {
    let options = query_options(json!({
        "sdkSettings": { "env": { "ANTHROPIC_API_KEY": "secret-settings-key" } },
    }));
    let logged = logged_claude_query_options(options.as_object().unwrap());
    assert_eq!(
        logged["settingKeys"],
        json!(["env", "showThinkingSummaries"])
    );
    assert!(!logged.to_string().contains("secret-settings-key"));
}

// 980 "gives a session with device access the device block and the ToolSearch line to load it" and
// 986 "leaves the device block out without device access or without T3 tools"
#[test]
fn the_device_block_needs_device_access_and_our_tools() {
    for (mcp, devices) in [(true, true), (true, false), (false, true)] {
        let mut input = json!({ "deviceToolsAvailable": devices });
        if mcp {
            input["mcpServers"] =
                json!({ "t3-code": { "type": "http", "url": "http://127.0.0.1/mcp" } });
        }
        let options = query_options(input);
        let append = options["systemPrompt"]["append"].as_str().unwrap_or("");
        assert_eq!(append.contains("## Ortres devices"), mcp && devices);
        if mcp && devices {
            assert!(append.contains("ToolSearch"));
            assert!(append.contains("Use `delegate_task`"));
        }
    }
}

// 1067, 1086 and 1097: what an approval card adds
#[test]
fn an_approval_card_says_why_full_access_asks() {
    let shown = |mode: &str, prompt: &str, options: &ClaudeApprovalCallbackOptions<'_>| {
        Value::Object(claude_approval_presentation(mode, prompt, options))
    };
    let checked = ClaudeApprovalCallbackOptions {
        decision_reason: Some("\u{1b}[33mDangerous rm on a path built from a variable\u{1b}[39m"),
        matched_ask_rule: None,
        suppress_always_allow_rule: Some(true),
    };
    assert_eq!(
        shown(
            "bypassPermissions",
            r#"Claude wants to run rm -r -- "$rr/$h""#,
            &checked
        ),
        json!({
            "reason": "Dangerous rm on a path built from a variable",
            "fullAccessOverride": "provider_check",
            "options": [
                { "decision": "decline", "label": "Decline" },
                { "decision": "accept", "label": "Approve" },
            ],
        })
    );
    let rule = json!({ "source": "userSettings", "toolName": "Bash", "ruleContent": "git push:*" });
    let ruled = ClaudeApprovalCallbackOptions {
        decision_reason: None,
        matched_ask_rule: Some(&rule),
        suppress_always_allow_rule: None,
    };
    assert_eq!(
        shown("bypassPermissions", "Claude wants to run git push", &ruled),
        json!({ "fullAccessOverride": "ask_rule" })
    );
    let ordinary = ClaudeApprovalCallbackOptions {
        decision_reason: Some("Run make?"),
        matched_ask_rule: None,
        suppress_always_allow_rule: None,
    };
    assert_eq!(shown("default", "Run make?", &ordinary), json!({}));
}

// 1109, 1139 and 1195: what a card's answer tells the CLI
#[test]
fn an_answer_becomes_a_permission_result() {
    let input = json!({ "command": "make" });
    let result = |tool: &str, decision, suggestions: Option<&[Value]>, feedback, ceiling| {
        permission_result_from_decision(&PermissionResultInput {
            tool_name: tool,
            decision,
            tool_input: input.as_object().unwrap(),
            tool_use_id: "tool",
            suggestions,
            feedback,
            managed_ceiling: ceiling,
        })
    };
    let decline = ProviderApprovalDecision::Decline;
    let session = ProviderApprovalDecision::AcceptForSession;
    for (feedback, message) in [
        (None, "User declined tool execution."),
        (
            Some("  Use the dry-run flag first. "),
            "The user declined this tool call and said:\nUse the dry-run flag first.",
        ),
    ] {
        let denied = result("Bash", decline, None, feedback, None);
        assert_eq!(denied["behavior"], "deny");
        assert_eq!(denied["decisionClassification"], "user_reject");
        assert_eq!(denied["message"], message);
        assert_eq!(denied.get("interrupt"), None);
    }
    let rule = |tool: Value, destination: &str| {
        json!({
            "type": "addRules", "rules": [tool], "behavior": "allow", "destination": destination,
        })
    };
    let status = json!({ "toolName": "Bash", "ruleContent": "git status" });
    let local = [rule(status.clone(), "localSettings")];
    let allowed = result("Bash", session, Some(&local), None, None);
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(
        allowed["updatedPermissions"],
        json!([rule(status, "session")])
    );
    // Under an administrator's ceiling a suggested mode switch is dropped; the rule stays.
    let edit = rule(json!({ "toolName": "Edit" }), "session");
    let suggested = [
        json!({ "type": "setMode", "mode": "acceptEdits", "destination": "session" }),
        edit.clone(),
    ];
    let managed = result("Edit", session, Some(&suggested), None, Some(true));
    assert_eq!(managed["updatedPermissions"], json!([edit]));
    let tool = "mcp__t3__custom_tool";
    let whole = result(tool, session, None, None, None);
    assert_eq!(
        whole["updatedPermissions"],
        json!([rule(json!({ "toolName": tool }), "session")])
    );
}

// 314 "selects the native history head for $name" (6 cases) and 355 "recognizes history that ends
// on a failed request"
#[test]
fn a_resumed_history_ends_before_its_interruption() {
    let entry = |uuid: &str, role: &str, content: Value| {
        json!({
            "uuid": uuid, "type": role, "message": { "role": role, "content": content },
        })
    };
    let prompt = entry("prompt", "user", json!("Do the work"));
    let stop = entry("stop", "user", json!("[Request interrupted by user]"));
    let completed = entry(
        "completed-tool",
        "user",
        json!([{ "type": "tool_result", "tool_use_id": "done", "content": "Saved", "is_error": false }]),
    );
    let call = entry(
        "call",
        "assistant",
        json!([{ "type": "tool_use", "id": "pending", "name": "Bash", "input": {} }]),
    );
    let refused = entry(
        "stopped-tool",
        "user",
        json!([{
            "type": "tool_result",
            "tool_use_id": "pending",
            "content": "The user doesn't want to proceed with this tool use. STOP",
            "is_error": true,
        }]),
    );
    let interrupted_tool = entry(
        "stop",
        "user",
        json!("[Request interrupted by user for tool use]"),
    );
    let interrupted_reply = entry(
        "stop",
        "user",
        json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
    );
    let partial = entry("reply", "assistant", json!("Partial response"));
    let ordinary = entry("reply", "assistant", json!("Continue where you left off."));
    let done = entry("reply", "assistant", json!("Done"));
    let failed = json!({
        "uuid": "failed",
        "type": "assistant",
        "message": { "content": "API Error: Request rejected (429)", "model": "<synthetic>" },
    });
    for (messages, head, ends_on_failed_request) in [
        (
            vec![&prompt, &partial, &interrupted_reply],
            Some("reply"),
            false,
        ),
        (
            vec![&prompt, &completed, &call, &refused, &interrupted_tool],
            Some("call"),
            false,
        ),
        (vec![&prompt, &stop], Some("prompt"), false),
        (
            vec![&prompt, &completed, &stop],
            Some("completed-tool"),
            false,
        ),
        (vec![&prompt, &call, &refused], None, false),
        (vec![&prompt, &ordinary], None, false),
        (vec![&prompt, &failed], None, true),
        (vec![&prompt, &done], None, false),
    ] {
        let messages: Vec<Value> = messages.into_iter().cloned().collect();
        let history = claude_resume_history(&messages, None);
        assert_eq!(history.resume_session_at.as_deref(), head);
        assert_eq!(history.ends_on_failed_request, ends_on_failed_request);
    }
}

/// The tools a toolkit file annotates `Tool.Readonly, true`, with a name constant kept as it is.
fn read_only_tools(source: &'static str) -> Vec<&'static str> {
    let mut tools = Vec::new();
    for tool in source.split("Tool.make(").skip(1) {
        let name = tool.split(',').next().unwrap().trim().trim_matches('"');
        let annotated: Vec<&str> = tool
            .split(".annotate(Tool.Readonly, ")
            .skip(1)
            .map(|rest| rest.split(')').next().unwrap())
            .collect();
        if annotated == ["true"] {
            tools.push(name);
        }
    }
    tools
}

// 829 "matches the read-only allowlist to the orchestrator toolkit annotations"
#[test]
fn pre_approves_only_tools_annotated_read_only() {
    macro_rules! toolkit {
        ($name:literal) => {
            include_str!(concat!(
                "../../../../../../apps/server/src/mcp/toolkits/",
                $name,
                "/tools.ts"
            ))
        };
    }
    let mut annotated: Vec<String> = [
        toolkit!("orchestrator"),
        toolkit!("thread"),
        toolkit!("worktree"),
        toolkit!("project"),
        toolkit!("environment"),
        toolkit!("theme"),
        toolkit!("previewControls"),
        toolkit!("html"),
        toolkit!("message"),
    ]
    .into_iter()
    .flat_map(read_only_tools)
    .map(|tool| match tool {
        "HTML_RENDER_TOOL_NAME" => "html_render",
        "SEND_TO_USER_TOOL_NAME" => "send_to_user",
        tool => tool,
    })
    .map(|tool| format!("mcp__t3-code__{tool}"))
    .collect();
    // `ClaudeAdapterV2.ts` does not pre-approve this one either, so it asks.
    let asks = "mcp__t3-code__t3_agent_profiles";
    assert!(annotated.iter().any(|tool| tool == asks));
    annotated.retain(|tool| tool != asks);
    annotated.sort();
    let mut allowed = CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS.to_vec();
    allowed.sort_unstable();
    assert_eq!(allowed, annotated);
}
