use ortres_provider::provider_core::server_text_generation_operations::ThreadTitleGenerationResult;
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_prompts::{
    BranchNamePromptInput, CommitMessagePromptInput, PrContentPromptInput,
};
use ortres_provider::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::claude_text_generation::fake_cli::{
    FakeCli, Invocation, Reply, current_directory, environment, fail, services,
};
use super::*;

/// What the fake `codex mcp list` answers.
#[derive(Clone)]
enum McpList {
    Servers(Vec<(&'static str, bool)>),
    Exit(i32),
}

/// `FakeCodexInput` and the settings `withFakeCodexEnv` takes.
#[derive(Clone)]
struct Fake {
    output: Value,
    require_image: bool,
    require_arg: Option<String>,
    forbid_arg: Option<&'static str>,
    mcp_servers: McpList,
    required_cwd: Option<String>,
    require_instructions: Option<&'static str>,
    require_mcp_servers_off: Vec<&'static str>,
    require_originator: Option<&'static str>,
    launch_args: String,
    models: Vec<&'static str>,
    default_model: Option<&'static str>,
    custom_models: Value,
    managed_runtime: bool,
}

fn fake(output: Value) -> Fake {
    Fake {
        output,
        require_image: false,
        require_arg: None,
        forbid_arg: None,
        mcp_servers: McpList::Servers(Vec::new()),
        required_cwd: None,
        require_instructions: None,
        require_mcp_servers_off: Vec::new(),
        require_originator: None,
        launch_args: String::new(),
        models: Vec::new(),
        default_model: None,
        custom_models: Value::Null,
        managed_runtime: false,
    }
}

/// The names in `"name"={enabled=false}` entries.
fn names_turned_off(table: &str) -> Vec<String> {
    table
        .split("={enabled=false}")
        .filter_map(|part| {
            let name = part.strip_suffix('"')?;
            Some(name[name.rfind('"')? + 1..].to_string())
        })
        .collect()
}

/// Like Codex: a later mcp_servers={...} override replaces servers earlier -c flags defined.
fn check_mcp_servers(fake: &Fake, args: &[String]) -> Result<(), Reply> {
    let mut servers: Vec<(String, bool)> = Vec::new();
    let mut off: Vec<String> = Vec::new();
    for pair in args.windows(2) {
        let [flag, value] = pair else { continue };
        if flag != "-c" && flag != "--config" {
            continue;
        }
        if value.starts_with("mcp_servers={") {
            let named = names_turned_off(value);
            servers.retain_mut(|(name, transport)| {
                *transport = false;
                named.contains(name)
            });
            off.extend(named);
        } else if let Some(rest) = value.strip_prefix("mcp_servers.") {
            let mut parts = rest.split(['.', '=']);
            let (name, key) = (parts.next().unwrap(), parts.next().unwrap_or_default());
            if *value == format!("mcp_servers.{name}.enabled=false") {
                off.push(name.to_string());
            }
            let has_transport = key == "url" || key == "command";
            match servers.iter_mut().find(|(known, _)| known == name) {
                Some((_, transport)) => *transport |= has_transport,
                // An enabled flag alone toggles a server another layer (config.toml) defines.
                None if key == "enabled" => {}
                None => servers.push((name.to_string(), has_transport)),
            }
        }
    }
    if let Some((name, _)) = servers.iter().find(|(_, transport)| !transport) {
        return Err(fail(
            &format!("Error loading config.toml: invalid transport in `mcp_servers.{name}`"),
            12,
        ));
    }
    for name in &fake.require_mcp_servers_off {
        if !off.iter().any(|known| known == name) {
            return Err(fail(&format!("MCP server left on: {name}"), 13));
        }
    }
    Ok(())
}

/// The script `makeFakeCodexBinary` writes.
fn run_fixture(fake: &Fake, run: &Invocation) -> Reply {
    if run.is_mcp_list() {
        return match &fake.mcp_servers {
            McpList::Exit(exit_code) => fail("", *exit_code),
            McpList::Servers(servers) => Reply {
                stdout: servers
                    .iter()
                    .map(|(name, enabled)| json!({ "name": name, "enabled": enabled }))
                    .collect::<Value>()
                    .to_string(),
                ..Reply::default()
            },
        };
    }
    if let Err(reply) = check_mcp_servers(fake, &run.args) {
        return reply;
    }
    let args = format!(" {} ", run.args.join(" "));
    let originator = run
        .env
        .get("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
        .map(String::as_str);
    if fake.require_originator.is_some() && originator != fake.require_originator {
        return fail(&format!("unexpected originator: {originator:?}"), 14);
    }
    if fake
        .required_cwd
        .as_ref()
        .is_some_and(|cwd| *cwd != run.cwd)
    {
        return fail("cannot inspect checkout", 10);
    }
    let instructions = run
        .args
        .iter()
        .filter_map(|arg| arg.strip_prefix("developer_instructions="))
        .map(|value| serde_json::from_str::<String>(value).unwrap())
        .next_back()
        .unwrap_or_default();
    if fake
        .require_instructions
        .is_some_and(|required| !instructions.contains(required))
    {
        return fail("missing writer task", 11);
    }
    if fake
        .require_arg
        .as_ref()
        .is_some_and(|arg| !args.contains(&format!(" {arg} ")))
    {
        return fail(&format!("missing arg in: {args}"), 8);
    }
    if fake
        .forbid_arg
        .is_some_and(|arg| args.contains(&format!(" {arg} ")))
    {
        return fail(&format!("forbidden arg in: {args}"), 9);
    }
    if fake.require_image && run.value_after("--image").is_none() {
        return fail("missing --image input", 2);
    }
    let output_path = run.value_after("--output-last-message").unwrap();
    std::fs::write(output_path, format!("{}\n", fake.output)).unwrap();
    Reply::default()
}

fn generation_with(fake: Fake, cli: FakeCli, attachments_dir: &str) -> ProviderTextGeneration {
    let config = CodexTextGenerationSettings {
        binary_path: "codex".to_string(),
        home_path: String::new(),
        launch_args: fake.launch_args,
        custom_models: fake.custom_models,
    };
    let models: Vec<ServerProviderModel> = fake
        .models
        .iter()
        .map(|slug| {
            let mut model = json!({
                "slug": slug,
                "name": slug,
                "isCustom": false,
                "capabilities": null,
            });
            if fake.default_model == Some(slug) {
                model["isDefault"] = json!(true);
            }
            serde_json::from_value(model).unwrap()
        })
        .collect();
    let resolve_runtime = fake.managed_runtime.then(|| {
        let config = config.clone();
        Arc::new(move || {
            let runtime = CodexEffectiveRuntime {
                config: config.clone(),
                environment: environment(),
                lease: None,
            };
            Box::pin(async move { Ok(runtime) }) as BoxFuture<'static, _>
        }) as ResolveCodexRuntime
    });
    make_codex_text_generation(
        config,
        Some(environment()),
        Some(Arc::new(move || {
            let models = models.clone();
            Box::pin(async move { models })
        })),
        resolve_runtime,
        None,
        services(cli, attachments_dir),
    )
}

fn generation_in(fake: Fake, attachments_dir: &str) -> ProviderTextGeneration {
    let script = fake.clone();
    let cli = FakeCli::new(Arc::new(move |run, _| Some(run_fixture(&script, run))));
    generation_with(fake, cli, attachments_dir)
}

fn generation(fake: Fake) -> ProviderTextGeneration {
    generation_in(fake, "")
}

fn selection(model: &str, options: &[(&str, &str)]) -> ModelSelection {
    ModelSelection {
        instance_id: "codex".to_string(),
        model: model.to_string(),
        options: (!options.is_empty()).then(|| {
            options
                .iter()
                .map(|(id, value)| ProviderOptionSelection {
                    id: id.to_string(),
                    value: OptionValue::String(value.to_string()),
                })
                .collect()
        }),
    }
}

fn default_selection() -> ModelSelection {
    selection("gpt-5.4-mini", &[])
}

fn title_input(message: &str) -> ThreadTitlePromptInput {
    ThreadTitlePromptInput {
        linked_context: None,
        message: message.to_string(),
        project_title: None,
        previous_title: None,
        fork_source: None,
        attachments: None,
        instructions: None,
    }
}

async fn title_with(fake: Fake, model_selection: ModelSelection) -> ThreadTitleGenerationResult {
    generation(fake)
        .generate_thread_title(
            &current_directory(),
            &model_selection,
            title_input("Describe this change"),
        )
        .await
        .unwrap()
}

fn commit_input(branch: &str) -> CommitMessagePromptInput {
    CommitMessagePromptInput {
        branch: Some(branch.to_string()),
        staged_summary: "M README.md".to_string(),
        staged_patch: "diff --git a/README.md b/README.md".to_string(),
        include_branch: None,
        policy: None,
    }
}

fn branch_input(message: &str) -> BranchNamePromptInput {
    BranchNamePromptInput {
        naming: None,
        message: message.to_string(),
        attachments: None,
        policy: None,
    }
}

#[tokio::test]
async fn ends_a_stalled_cli_when_its_request_is_interrupted() {
    for stalls_in_mcp_list in [false, true] {
        let cli = FakeCli::new(Arc::new(move |run, _| {
            if run.is_mcp_list() == stalls_in_mcp_list {
                return None;
            }
            Some(run_fixture(&fake(json!({})), run))
        }));
        let (started, ended) = (Arc::clone(&cli.started), Arc::clone(&cli.ended));
        let generation = generation_with(fake(json!({})), cli, "");
        let request = tokio::spawn(async move {
            generation
                .generate_thread_title(
                    &current_directory(),
                    &default_selection(),
                    title_input("Name this thread"),
                )
                .await
        });
        started.notified().await;
        if !stalls_in_mcp_list {
            ended.notified().await;
            started.notified().await;
        }
        request.abort();
        ended.notified().await;
        assert!(request.await.unwrap_err().is_cancelled());
    }
}

#[tokio::test]
async fn dispatches_the_listed_model_for_the_selected_one() {
    for (selected, models, default_model, expected) in [
        (
            "gpt-5.6-luna",
            vec!["openai.gpt-5.6-luna"],
            None,
            "openai.gpt-5.6-luna",
        ),
        (
            "openai.gpt-5.6-luna",
            vec!["openai.gpt-5.6-luna"],
            None,
            "openai.gpt-5.6-luna",
        ),
        (
            "openai.gpt-5.6-luna",
            vec!["gpt-6-astra", "gpt-5.6-luna"],
            Some("gpt-6-astra"),
            "gpt-5.6-luna",
        ),
        (
            "gpt-6-luna",
            vec!["gpt-5.6-luna", "gpt-6-astra"],
            Some("gpt-6-astra"),
            "gpt-6-astra",
        ),
        ("gpt-6-luna", vec!["gpt-5.6-luna"], None, "gpt-5.6-luna"),
        ("gpt-6-luna", vec![], None, "gpt-6-luna"),
    ] {
        let result = title_with(
            Fake {
                models,
                default_model,
                require_arg: Some(format!("--model {expected}")),
                ..fake(json!({ "title": "Live title" }))
            },
            selection(selected, &[]),
        )
        .await;
        assert_eq!(result.title, "Live title");
    }
}

#[tokio::test]
async fn drops_the_requested_models_options_when_falling_back_to_another_model() {
    title_with(
        Fake {
            models: vec!["gpt-6-astra"],
            require_arg: Some(
                r#"--model gpt-6-astra --config model_reasoning_effort="low""#.to_string(),
            ),
            forbid_arg: Some(r#"service_tier="priority""#),
            ..fake(json!({ "title": "Live title" }))
        },
        selection(
            "gpt-6-luna",
            &[("reasoningEffort", "none"), ("serviceTier", "priority")],
        ),
    )
    .await;
}

#[tokio::test]
async fn sends_a_configured_custom_model_the_managed_snapshot_leaves_out() {
    title_with(
        Fake {
            models: vec!["gpt-6-astra", "gpt-5.6-luna"],
            default_model: Some("gpt-6-astra"),
            custom_models: json!(["gpt-5.6-luna-preview"]),
            managed_runtime: true,
            require_arg: Some(
                r#"--model gpt-5.6-luna-preview --config model_reasoning_effort="high""#
                    .to_string(),
            ),
            ..fake(json!({ "title": "Live title" }))
        },
        selection("gpt-5.6-luna-preview", &[("reasoningEffort", "high")]),
    )
    .await;
}

#[tokio::test]
async fn omits_a_persisted_service_tier_only_for_a_managed_runtime() {
    let tier = r#"service_tier="priority""#;
    for managed_runtime in [true, false] {
        generation(Fake {
            managed_runtime,
            forbid_arg: managed_runtime.then_some(tier),
            require_arg: (!managed_runtime).then(|| tier.to_string()),
            ..fake(json!({ "subject": "Update project", "body": "" }))
        })
        .generate_commit_message(
            &current_directory(),
            &selection("gpt-5.4", &[("serviceTier", "priority")]),
            commit_input("feature/chatgpt"),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn preserves_custom_pr_instructions_while_allowing_checkout_inspection() {
    let result = generation(Fake {
        launch_args: r#"--config 'developer_instructions="Use TEAM: as the PR title prefix"'"#
            .to_string(),
        required_cwd: Some(current_directory()),
        require_instructions: Some("Use TEAM: as the PR title prefix"),
        forbid_arg: Some("--config features.shell_tool=false"),
        mcp_servers: McpList::Servers(vec![
            ("augmenter", true),
            ("my.server", true),
            ("already-off", false),
        ]),
        require_arg: Some(
            r#"exec --config mcp_servers={"augmenter"={enabled=false},"my.server"={enabled=false}} --config developer_instructions="Use"#
                .to_string(),
        ),
        ..fake(json!({ "title": "Remove default shapes", "body": "Removes default shapes." }))
    })
    .generate_pr_content(
        &current_directory(),
        &default_selection(),
        PrContentPromptInput {
            base_branch: "main".to_string(),
            head_branch: "remove-default-shapes".to_string(),
            commit_summary: "Remove default shapes".to_string(),
            diff_summary: "shapes.ts | 2 --".to_string(),
            diff_patch: "-addDefaultShapes();".to_string(),
            change_request_template: None,
            thread_context: Some(
                "user: in a few minutes PR will be up then $babysit-pr".to_string(),
            ),
            produced_by: None,
            policy: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(result.title, "Remove default shapes");
}

#[tokio::test]
async fn turns_off_an_mcp_server_that_launch_args_define_without_dropping_its_transport() {
    let result = title_with(
        Fake {
            launch_args: r#"-c 'mcp_servers.t3-code.url="http://127.0.0.1:1/mcp"' -c 'mcp_servers.t3-code.enabled=true'"#
                .to_string(),
            mcp_servers: McpList::Servers(vec![("t3-code", true)]),
            require_mcp_servers_off: vec!["t3-code"],
            require_arg: Some(
                "--config features.apps=false --config mcp_servers.t3-code.enabled=false --ephemeral"
                    .to_string(),
            ),
            ..fake(json!({ "title": "Remove default shapes" }))
        },
        default_selection(),
    )
    .await;
    assert_eq!(result.title, "Remove default shapes");
}

#[tokio::test]
async fn keeps_mcp_servers_off_when_launch_args_set_their_own_table() {
    let result = title_with(
        Fake {
            launch_args: r#"-c 'mcp_servers={"my.server"={command="echo",enabled=true}}'"#
                .to_string(),
            mcp_servers: McpList::Servers(vec![("my.server", true), ("my server", true)]),
            require_arg: Some(
                r#"--config features.apps=false --config mcp_servers={"my.server"={enabled=false},"my server"={enabled=false}} --config mcp_servers.my server.enabled=false --ephemeral"#
                    .to_string(),
            ),
            ..fake(json!({ "title": "Remove default shapes" }))
        },
        default_selection(),
    )
    .await;
    assert_eq!(result.title, "Remove default shapes");
}

#[tokio::test]
async fn still_generates_when_codex_cannot_list_its_mcp_servers() {
    let branch = generation(Fake {
        mcp_servers: McpList::Exit(2),
        require_arg: Some(
            "--config features.plugins=false --config features.apps=false --ephemeral".to_string(),
        ),
        forbid_arg: Some("mcp_servers="),
        ..fake(json!({ "branch": "remove-default-shapes" }))
    })
    .generate_branch_name(
        &current_directory(),
        &default_selection(),
        branch_input("Remove default shapes from characters"),
    )
    .await;
    assert_eq!(branch, Ok("remove-default-shapes".to_string()));
}

#[tokio::test]
async fn keeps_plugins_and_apps_off_over_launch_args_that_turn_them_on() {
    let on = "--config features.plugins=true --config features.apps=true --config features.connectors=true";
    title_with(
        Fake {
            launch_args: on.to_string(),
            require_arg: Some(format!(
                "{on} --config features.connectors=false --config features.plugins=false --config features.apps=false --ephemeral"
            )),
            ..fake(json!({ "title": "Remove default shapes" }))
        },
        default_selection(),
    )
    .await;
}

#[tokio::test]
async fn keeps_user_hooks_off_over_launch_args_that_turn_them_on() {
    let result = title_with(
        Fake {
            launch_args: "--config features.hooks=true --enable hooks".to_string(),
            require_arg: Some(
                "--config features.codex_hooks=false --config features.hooks=false".to_string(),
            ),
            forbid_arg: Some("--enable"),
            ..fake(json!({ "title": "Hookless title" }))
        },
        default_selection(),
    )
    .await;
    assert_eq!(result.title, "Hookless title");
}

#[tokio::test]
async fn identifies_codex_exec_as_ortres() {
    let result = title_with(
        Fake {
            require_originator: Some("Ortres"),
            ..fake(json!({ "title": "Live title" }))
        },
        default_selection(),
    )
    .await;
    assert_eq!(result.title, "Live title");
}

#[tokio::test]
async fn passes_exec_safe_launch_args_into_codex_exec() {
    generation(Fake {
        launch_args: "--strict-config --oss --local-provider ollama --listen off".to_string(),
        require_arg: Some("--strict-config --oss --local-provider ollama".to_string()),
        forbid_arg: Some("--listen"),
        ..fake(json!({ "subject": "Add important change", "body": "" }))
    })
    .generate_commit_message(
        &current_directory(),
        &default_selection(),
        commit_input("feature/codex-effect"),
    )
    .await
    .unwrap();
}

/// Temp files belong to the request, not to an ambient scope, so a detached request has them.
#[tokio::test]
async fn generates_branch_names_from_a_background_task() {
    let generation = generation(fake(json!({ "branch": "feat/background-generation" })));
    let branch = tokio::spawn(async move {
        generation
            .generate_branch_name(
                &current_directory(),
                &default_selection(),
                branch_input("Please update session handling."),
            )
            .await
    })
    .await
    .unwrap();
    assert_eq!(branch, Ok("feat/background-generation".to_string()));
}

#[tokio::test]
async fn returns_the_refinement_signal_for_an_unresolved_subject() {
    assert_eq!(
        title_with(
            fake(json!({ "title": "Investigate issue", "needsRefinement": true })),
            default_selection(),
        )
        .await,
        ThreadTitleGenerationResult {
            title: "Investigate issue".to_string(),
            needs_refinement: Some(true),
        }
    );
}

#[tokio::test]
async fn resolves_persisted_attachment_ids_to_files_for_codex_image_inputs() {
    let attachments = tempfile::tempdir().unwrap();
    let image_path = attachments.path().join("thread-1-attachment.png");
    std::fs::write(&image_path, "hello").unwrap();
    let branch = generation_in(
        Fake {
            require_image: true,
            ..fake(json!({ "branch": "fix/ui-regression" }))
        },
        &attachments.path().to_string_lossy(),
    )
    .generate_branch_name(
        &current_directory(),
        &default_selection(),
        BranchNamePromptInput {
            attachments: Some(vec![json!({
                "type": "image",
                "id": "thread-1-attachment",
                "name": "bug.png",
                "mimeType": "image/png",
                "sizeBytes": 5,
            })]),
            ..branch_input("Fix layout bug from screenshot.")
        },
    )
    .await;
    assert_eq!(branch, Ok("fix/ui-regression".to_string()));
    assert!(image_path.is_file());
}

#[test]
fn finds_a_launch_argument_that_sets_the_mcp_table() {
    for (arg, expected) in [
        ("mcp_servers={}", true),
        ("x mcp_servers = {}", true),
        ("mcp_servers.a.url=\"x\"", false),
        ("my_mcp_servers={}", false),
    ] {
        assert_eq!(sets_mcp_table(arg), expected, "{arg}");
    }
}
