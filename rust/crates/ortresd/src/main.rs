mod source_control {
    pub mod built_in_drivers;
    pub mod server_source_control_host;
    pub mod source_control_discovery;
    pub mod source_control_host_secrets;
    pub mod source_control_provider_registry;
    pub mod source_control_repository_service;
    pub mod source_control_services;
    pub mod source_control_sign_in;
    pub mod test_drivers;
    pub mod test_host;
}
mod diagnostics {
    pub mod process_diagnostics;
    pub mod process_resource_monitor;
}
mod server_ownership;
mod background {
    pub mod background_policy;
    pub mod host_power_monitor;
}
mod acp_registry_catalog;
mod acp_registry_host;
mod acp_registry_routes;
mod peer {
    pub mod link_thread_http;
    pub mod peer_links;
    pub mod peer_mcp_client;
    pub mod peer_thread_relay;
}
mod server_runtime_state;
mod policy {
    pub mod managed_limits;
    pub mod managed_policy;
}
mod mcp {
    pub mod mcp_invocation_context;
    pub mod preview_automation_broker;
}
mod environment {
    pub mod remote_open_targets;
}
mod agent_profiles {
    pub mod agent_profile_service;
}
mod active_shell_index;
mod active_threads;
#[path = "project/agent_session_json.rs"]
mod agent_session_json;
mod agent_sessions;
#[path = "provider/antigravity_auth_support/mod.rs"]
mod antigravity_auth_support;
#[path = "provider/antigravity_callback.rs"]
mod antigravity_callback;
#[path = "provider/antigravity_cli_release.rs"]
mod antigravity_cli_release;
#[path = "provider/acp/antigravity_profile_paths.rs"]
mod antigravity_profile_paths;
#[path = "provider/acp/antigravity_session_files.rs"]
mod antigravity_session_files;
#[path = "provider/drivers/antigravity_skills/mod.rs"]
mod antigravity_skills;
mod assets;
mod attach;
mod attachments_create_upload_url;
mod attachments_delete;
mod auth;
#[path = "auth/desktop_bootstrap_token.rs"]
mod auth_desktop_bootstrap_token;
#[path = "auth/dpop.rs"]
mod auth_dpop;
#[path = "auth/mtls_pki/mod.rs"]
mod auth_mtls_pki;
#[path = "auth/policy.rs"]
mod auth_policy;
#[path = "auth/replay_markers.rs"]
mod auth_replay_markers;
#[path = "auth/server_secret_store.rs"]
mod auth_server_secret_store;
#[path = "auth/session_tokens.rs"]
mod auth_session_tokens;
#[path = "auth/transport_security.rs"]
mod auth_transport_security;
#[path = "auth/utils.rs"]
mod auth_utils;
mod cloud {
    pub mod boot_service;
    #[path = "config.rs"]
    pub mod config;
    #[path = "environment_keys.rs"]
    pub mod environment_keys;
    pub mod npm_release;
    pub mod pinned_runtime;
    #[path = "pinned_runtime/published_archive.rs"]
    pub mod published_archive;
    #[path = "relay_client_ledger.rs"]
    pub mod relay_client_ledger;
    pub mod service_launcher_client;
    pub mod service_preflight;
    #[path = "service_protocol.rs"]
    pub mod service_protocol;
    #[path = "service_selection_lock.rs"]
    pub mod service_selection_lock;
    #[path = "user_manager_oom.rs"]
    pub mod user_manager_oom;
}
mod checkpoint_authored_paths;
mod checkpoint_context;
mod checkpoint_diff;
mod checkpoint_turn_range;
mod claude_model_options;
#[path = "provider/codex_chat_gpt_models.rs"]
mod codex_chat_gpt_models;
#[path = "provider/codex_chat_gpt_session_lock.rs"]
mod codex_chat_gpt_session_lock;
#[path = "provider/codex_mcp_elicitation.rs"]
mod codex_mcp_elicitation;
mod codex_model_options;
mod compile_cache;
mod db;
mod desktop_update {
    pub mod desktop_app_update;
    #[path = "desktop_update_marker.rs"]
    pub mod desktop_update_marker;
}
mod device;
mod diff_contents;
mod file_search;
mod forge {
    pub mod source_control_core {
        #[path = "server_discovery/mod.rs"]
        pub mod server_discovery;
        pub mod server_driver;
        pub mod server_issue_tracker_host;
        pub mod server_merge_message;
        pub mod server_source_control_rate_limit;
        pub mod shared_definition;
    }
    pub mod ssh {
        pub mod auth;
        #[path = "command/mod.rs"]
        pub mod command;
        pub mod errors;
    }
    pub mod tailscale {
        #[path = "tailscale/dialed_host_port.rs"]
        pub mod dialed_host_port;
        pub mod index;
        #[path = "tailscale/read_tailscale_status.rs"]
        pub mod read_tailscale_status;
        #[allow(clippy::module_inception)]
        pub mod tailscale;
    }
    pub mod source_control_azure_devops {
        pub mod server_azure_dev_ops_change_request_template;
        #[path = "server_azure_dev_ops_cli/mod.rs"]
        pub mod server_azure_dev_ops_cli;
        #[path = "server_azure_dev_ops_issue_json/mod.rs"]
        pub mod server_azure_dev_ops_issue_json;
        #[path = "server_azure_dev_ops_issue_json/to_reactions.rs"]
        pub mod server_azure_dev_ops_issue_json_to_reactions;
        pub mod server_azure_dev_ops_issue_tracker;
        pub mod server_azure_dev_ops_pull_request_cli;
        #[path = "server_azure_dev_ops_pull_request_json/mod.rs"]
        pub mod server_azure_dev_ops_pull_request_json;
        pub mod server_azure_dev_ops_pull_requests;
        pub mod server_azure_dev_ops_source_control_provider;
        pub mod server_driver;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod source_control_bitbucket {
        pub mod server_bitbucket_api;
        pub mod server_bitbucket_pull_request_api;
        pub mod server_bitbucket_pull_request_json;
        pub mod server_bitbucket_pull_request_provider;
        pub mod server_bitbucket_pull_requests;
        pub mod server_bitbucket_source_control_provider;
        pub mod server_driver;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod source_control_gitcafe {
        pub mod server_driver;
        pub mod server_git_cafe_api;
        pub mod server_git_cafe_credentials;
        pub mod server_git_cafe_hosts;
        pub mod server_git_cafe_pull_request_json;
        #[path = "server_git_cafe_pull_request_json/repository_on_host.rs"]
        pub mod server_git_cafe_pull_request_json_repository_on_host;
        pub mod server_git_cafe_pull_request_provider;
        pub mod server_git_cafe_source_control_provider;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod source_control_tanstack_source {
        pub mod server_driver;
        pub mod server_tan_stack_source_api;
        pub mod server_tan_stack_source_credentials;
        pub mod server_tan_stack_source_events;
        pub mod server_tan_stack_source_hosts;
        pub mod server_tan_stack_source_issue_tracker;
        pub mod server_tan_stack_source_json;
        #[path = "server_tan_stack_source_listing.rs"]
        pub mod server_tan_stack_source_listing;
        pub mod server_tan_stack_source_pull_request_provider;
        pub mod server_tan_stack_source_source_control_provider;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod source_control_github {
        pub mod server_driver;
        pub mod server_git_hub_app_access;
        pub mod server_git_hub_app_sign_in;
        #[path = "server_git_hub_change_request_template.rs"]
        pub mod server_git_hub_change_request_template;
        pub mod server_git_hub_cli_process;
        pub mod server_git_hub_conditional_checks;
        pub mod server_git_hub_credentials;
        pub mod server_git_hub_graph_ql_client;
        pub mod server_git_hub_http_client;
        pub mod server_git_hub_issue_json;
        pub mod server_git_hub_issue_templates;
        pub mod server_git_hub_issue_tracker;
        pub mod server_git_hub_media_fetch;
        pub mod server_git_hub_pull_request_events;
        pub mod server_git_hub_pull_request_provider;
        pub mod server_git_hub_pull_requests;
        #[path = "server_git_hub_quota.rs"]
        pub mod server_git_hub_quota;
        pub mod server_git_hub_repository_resolution;
        pub mod server_git_hub_request_policy;
        pub mod server_git_hub_rest;
        pub mod server_git_hub_source_control_provider;
        pub mod server_github_stack_actions;
        pub mod server_github_stack_rebase;
        pub mod shared_definition;
        pub mod shared_icon;
        pub mod shared_reference_autolinks;
    }
    pub mod issue_tracker_linear {
        pub mod server_driver;
        pub mod server_linear_api;
        #[path = "server_linear_issue_tracker/mod.rs"]
        pub mod server_linear_issue_tracker;
        pub mod shared_issue_url;
    }
    pub mod source_control_gitlab {
        pub mod server_driver;
        pub mod server_git_lab_auth_status;
        #[path = "server_git_lab_cli/mod.rs"]
        pub mod server_git_lab_cli;
        pub mod server_git_lab_issue_tracker;
        #[path = "server_git_lab_merge_request_json/mod.rs"]
        pub mod server_git_lab_merge_request_json;
        #[path = "server_git_lab_merge_request_json/decode_json_result.rs"]
        pub mod server_git_lab_merge_request_json_decode_json_result;
        #[path = "server_git_lab_merge_request_json/effect_result.rs"]
        pub mod server_git_lab_merge_request_json_effect_result;
        #[path = "server_git_lab_merge_request_json/pull_request_actor.rs"]
        pub mod server_git_lab_merge_request_json_pull_request_actor;
        #[path = "server_git_lab_merge_request_json/pull_request_checks_state.rs"]
        pub mod server_git_lab_merge_request_json_pull_request_checks_state;
        #[path = "server_git_lab_merge_request_json/pull_request_conversation_thread.rs"]
        pub mod server_git_lab_merge_request_json_pull_request_conversation_thread;
        #[path = "server_git_lab_merge_request_json/pull_request_label.rs"]
        pub mod server_git_lab_merge_request_json_pull_request_label;
        #[path = "server_git_lab_merge_request_json/raw_user.rs"]
        pub mod server_git_lab_merge_request_json_raw_user;
        pub mod server_git_lab_pull_request_cli;
        pub mod server_git_lab_pull_request_provider;
        pub mod server_git_lab_source_control_provider;
        pub mod shared_definition;
        pub mod shared_icon;
        #[path = "shared_reference_autolinks.rs"]
        pub mod shared_reference_autolinks;
    }
    pub mod source_control_forgejo {
        pub mod server_driver;
        #[path = "server_forgejo_change_request_template.rs"]
        pub mod server_forgejo_change_request_template;
        #[path = "server_forgejo_cli/mod.rs"]
        pub mod server_forgejo_cli;
        pub mod server_forgejo_issue_tracker;
        pub mod server_forgejo_pull_request_provider;
        pub mod server_forgejo_required_checks;
        pub mod server_forgejo_source_control_provider;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod source_control_cursor_origin {
        pub mod server_driver;
        pub mod server_origin_cli;
        pub mod server_origin_pull_request_provider;
        pub mod server_origin_pull_requests;
        pub mod server_origin_source_control_provider;
        pub mod shared_definition;
        pub mod shared_icon;
    }
    pub mod issue_tracker_vikunja {
        #[path = "server_vikunja_api/list_project_users.rs"]
        pub mod list_project_users;
        pub mod server_driver;
        pub mod server_vikunja_api;
        pub mod server_vikunja_issue_tracker;
        pub mod shared_issue_url;
    }
    pub mod secret_provider_definitions {
        pub mod registry;
    }
    pub mod secret_provider_onepassword {
        pub mod server_driver;
        pub mod shared_definition;
    }
    pub mod source_control_definitions;
}
mod git;
mod git_branch_run;
mod git_command_error;
mod git_execute;
mod git_failure_detail;
mod git_failure_reason;
mod git_pull;
mod git_pull_run;
mod git_ref_run;
mod git_switch_ref;
mod git_switch_ref_run;
mod git_worktree_add;
mod git_worktree_remove;
mod git_worktree_run;
#[path = "guest/guest_view.rs"]
mod guest_view;
mod http_cors;
mod ignore_patterns;
mod image_mime;
mod inference;
#[path = "inference/inference_image_verdicts.rs"]
mod inference_image_verdicts;
#[path = "inference/inference_stops.rs"]
mod inference_stops;
mod internal;
mod iso;
mod keybinding_shortcut;
mod keybinding_when;
mod keybindings_config;
mod legacy_server_owner;
mod lenient_json;
mod linked_threads;
mod list_delta;
mod list_entries;
mod list_folders;
mod list_refs;
#[path = "inference/local_engine_adapters/mod.rs"]
mod local_engine_adapters;
#[path = "policy/managed_settings/mod.rs"]
mod managed_settings;
#[path = "policy/managed_updates.rs"]
mod managed_updates;
mod marketplace;
mod mcp_apps {
    pub mod mcp_app_model_context;
    #[path = "mcp_app_snapshot.rs"]
    pub mod mcp_app_snapshot;
}
#[path = "process/external_launcher/mod.rs"]
mod external_launcher;
#[path = "mcp/toolkits/attachment/input.rs"]
mod mcp_attachment_input;
mod mcp_tools;
mod methods;
mod net;
mod no_copy_on_write;
mod node_calls;
#[path = "process/non_blocking_spawner.rs"]
mod non_blocking_spawner;
mod older_settled;
mod orchestration_get_native_child_work;
mod orchestration_get_worktree_thread_ids;
mod orchestration_worker_schedule;
#[cfg(test)]
mod orchestration_writes;
mod owned_tables;
#[path = "auth/payload_signer.rs"]
mod payload_signer;
#[path = "preview/pdf_document_navigation.rs"]
mod pdf_document_navigation;
mod peer_links;
mod pr_linked_threads;
#[path = "preview/preview_agent_activity.rs"]
mod preview_agent_activity;
mod process_runner;
#[path = "preview/server_browser_contexts.rs"]
mod server_browser_contexts;
#[path = "process/spawn_worker/mod.rs"]
mod spawn_worker;
mod project {
    #[path = "git_clone_progress.rs"]
    pub mod git_clone_progress;
    pub mod project_clone_git;
    pub mod project_clone_rpc;
    #[path = "project_clone_tracker.rs"]
    pub mod project_clone_tracker;
    pub mod project_enrichment_service;
    pub mod project_favicon_resolver;
    pub mod repository_identity;
    #[path = "t3_project_file_loader.rs"]
    pub mod t3_project_file_loader;
    pub mod worktree_container;
    #[path = "worktree_setup_tracker.rs"]
    pub mod worktree_setup_tracker;
}
mod project_shells;
mod preview {
    pub mod desktop_browser_channel;
    #[path = "manager/mod.rs"]
    pub mod manager;
    #[path = "preview_browser/mod.rs"]
    pub mod preview_browser;
    #[path = "preview_browser_host.rs"]
    pub mod preview_browser_host;
    #[path = "server_browser_page/mod.rs"]
    pub mod server_browser_page;
    #[path = "session_control.rs"]
    pub mod session_control;
}
#[path = "provider/provider_installation_gate.rs"]
mod provider_installation_gate;
mod provider {
    mod acp {
        pub mod antigravity_acp_support;
        #[path = "antigravity_client_files.rs"]
        pub mod antigravity_client_files;
    }
    #[path = "antigravity_usage_limits.rs"]
    pub mod antigravity_usage_limits;
    #[path = "claude_reset_credits.rs"]
    pub mod claude_reset_credits;
    #[path = "claude_usage_limits.rs"]
    pub mod claude_usage_limits;
    #[path = "codex_auth_callback_page.rs"]
    pub mod codex_auth_callback_page;
    #[path = "codex_managed_token_protocol.rs"]
    pub mod codex_managed_token_protocol;
    #[path = "codex_model_catalog.rs"]
    pub mod codex_model_catalog;
    #[path = "harness_discovery/mod.rs"]
    pub mod harness_discovery;
    pub mod drivers {
        #[path = "claude_driver/mod.rs"]
        pub mod claude_driver;
        pub mod claude_executable;
        pub mod claude_home;
        pub mod claude_skill_dispatch;
        #[path = "claude_skills/mod.rs"]
        pub mod claude_skills;
        #[path = "codex_home_layout/mod.rs"]
        pub mod codex_home_layout;
        pub mod antigravity_usage_reader {
            pub mod usage_candidates;
        }
        pub mod antigravity_usage;
        pub mod claude_maintenance;
        pub mod codex_driver;
        pub mod codex_managed_provider;
        pub mod codex_usage;
    }
    pub mod antigravity_adapter_v2;
    pub mod antigravity_auth;
    pub mod antigravity_installation;
    pub mod antigravity_provider;
    pub mod claude_code_model_routes;
    pub mod claude_provider;
    pub mod codex_app_server_client_factory;
    pub mod codex_fallback_instructions;
    pub mod codex_gateway;
    pub mod codex_installation;
    pub mod codex_managed_home;
    pub mod codex_managed_token_broker;
    pub mod codex_provider;
    pub mod codex_usage_limits;
    #[path = "document_text.rs"]
    pub mod document_text;
    pub mod errors;
    #[path = "event_ndjson_logger/mod.rs"]
    pub mod event_ndjson_logger;
    pub mod managed_release;
    pub mod model_manifest;
    #[path = "project_settings_override_sweep.rs"]
    pub mod project_settings_override_sweep;
    #[path = "provider_compatibility.rs"]
    pub mod provider_compatibility;
    pub mod provider_credential_store;
    pub mod provider_host_live;
    pub mod provider_instance_registry;
    pub mod provider_instance_registry_mutator;
    #[path = "provider_maintenance_command_coordinator.rs"]
    pub mod provider_maintenance_command_coordinator;
    pub mod provider_orchestration_adapter_infrastructure;
    pub mod provider_registry;
    #[path = "provider_status_cache.rs"]
    pub mod provider_status_cache;
    #[path = "provider_workspace_id.rs"]
    pub mod provider_workspace_id;
    #[path = "unavailable_provider_snapshot.rs"]
    pub mod unavailable_provider_snapshot;
    #[path = "user_input_attachments.rs"]
    pub mod user_input_attachments;
}
mod proxy;
mod pull_request {
    pub mod pull_request_change_breakdown;
    pub mod pull_request_provider_registry;
    pub mod pull_request_read_cache;
    #[path = "pull_request_review_guide_normalize.rs"]
    pub mod pull_request_review_guide_normalize;
    #[path = "pull_request_review_position.rs"]
    pub mod pull_request_review_position;
    pub mod pull_request_sync_key;
    pub mod pull_request_service {
        pub mod caller_context;
        pub mod detail_cache;
        pub mod effect_cache;
        pub mod filter_options_limit;
        pub mod preview_uncached;
        pub mod provider_api;
        pub mod pull_request_merge_event;
        pub mod pull_request_rpc;
        pub mod read_repository;
        pub mod reference_key;
        pub mod refresh_after_turn;
        pub mod revalidate;
        pub mod update_comment;
        pub mod verdict_labels;
    }
    pub mod pull_request_review_guide_input;
    pub mod pull_request_review_guide_service;
}
#[path = "pull_request/pull_request_viewed_files.rs"]
mod pull_request_viewed_files;
mod request_url;
#[path = "provider/reset_credit_coordinator.rs"]
mod reset_credit_coordinator;
#[path = "resource_monitor/resource_attribution.rs"]
mod resource_attribution;
mod resource_monitor {
    #[path = "desktop_host_channel/mod.rs"]
    pub mod desktop_host_channel;
    #[path = "host_resources.rs"]
    pub mod host_resources;
    pub mod model;
    pub mod native_monitor_client;
    pub mod resource_monitor;
    pub mod resource_monitor_binary;
    pub mod resource_monitor_history;
}
mod review_commits;
mod rpc_initial_items;
mod rpc_log;
mod rpc_scopes;
mod scheduled_tasks;
mod scheduling {
    #[path = "due_hint.rs"]
    pub mod due_hint;
    #[path = "scheduler.rs"]
    pub mod scheduler;
}
mod server_activation;
#[path = "forge/source_control_azure_devops/server_azure_cli_launcher.rs"]
mod server_azure_cli_launcher;
#[path = "forge/source_control_azure_devops/server_azure_dev_ops_blob_zip.rs"]
mod server_azure_dev_ops_blob_zip;
mod server_get_thread_inference_stop;
#[path = "forge/source_control_github/server_git_hub_auth_status.rs"]
mod server_git_hub_auth_status;
#[path = "forge/source_control_github/server_git_hub_pull_request_api/mod.rs"]
mod server_git_hub_pull_request_api;
#[path = "forge/source_control_github/server_git_hub_pull_request_json.rs"]
mod server_git_hub_pull_request_json;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/list_item_fields.rs"]
mod server_git_hub_pull_request_json_list_item_fields;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_check.rs"]
mod server_git_hub_pull_request_json_pull_request_check;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_comment.rs"]
mod server_git_hub_pull_request_json_pull_request_comment;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_label.rs"]
mod server_git_hub_pull_request_json_pull_request_label;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/review_events.rs"]
mod server_git_hub_pull_request_json_review_events;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/unset_timestamp.rs"]
mod server_git_hub_pull_request_json_unset_timestamp;
mod server_lifecycle_events;
#[path = "forge/source_control_core/server_pull_request_utils.rs"]
mod server_pull_request_utils;
mod server_refresh_usage_rates;
mod server_settings;
#[path = "forge/source_control_core/server_source_control_host.rs"]
mod server_source_control_host;
#[path = "forge/source_control_core/server_source_control_provider.rs"]
mod server_source_control_provider;
mod settings_models;
mod settings_nested;
mod settings_plain;
#[path = "secrets/settings_secret_value.rs"]
mod settings_secret_value;
mod shell_snapshot_rpcs;
mod sidecar;
mod socket;
mod speech {
    #[path = "platform.rs"]
    pub mod platform;
}
#[path = "vcs/checkout_cloner.rs"]
mod checkout_cloner;
#[path = "usage/codex_usage_history.rs"]
mod codex_usage_history;
#[path = "vcs/git_index_stat.rs"]
mod git_index_stat;
#[path = "vcs/remove_empty_directory.rs"]
mod remove_empty_directory;
#[path = "environment/server_environment_label.rs"]
mod server_environment_label;
#[path = "environment/server_environment_machine.rs"]
mod server_environment_machine;
#[path = "environment/stale_while_revalidate.rs"]
mod stale_while_revalidate;
mod agent_assets {
    pub mod agent_assets_scanner;
    pub mod rpc;
    pub mod skill_library;
}
#[path = "utils/subscribe_before_snapshot.rs"]
mod subscribe_before_snapshot;
mod task_detail;
mod task_folder;
#[path = "tasks/task_input.rs"]
mod task_input;
#[path = "tasks/task_rollup.rs"]
mod task_rollup;
#[path = "tasks/task_row.rs"]
mod task_row;
#[path = "tasks/task_service.rs"]
mod task_service;
#[path = "team/team_document/mod.rs"]
mod team_document;
#[path = "team/team_move.rs"]
mod team_move;
mod team_workspace;
#[path = "team/team_workspace_service.rs"]
mod team_workspace_service;
mod terminal_history;
mod terminal_process;
mod terminal_sanitize;
mod terminal_sequence;
mod terminal_wire;
mod thread_projection_rpcs;
mod thread_search_rpcs;
mod thread_titles;
mod turn_diff;
mod turn_diff_authored;
mod turn_diff_repositories;
mod turn_item;
mod usage_aggregator;
mod usage_antigravity;
mod issue {
    pub mod issue_rpc;
    pub mod issue_service;
    pub mod issue_tracker_connections;
    pub mod issue_tracker_host_live;
    pub mod issue_tracker_registry;
    pub mod issue_tracker_registry_live;
}
mod usage_claude;
mod usage_codex;
mod usage_codex_history;
mod usage_codex_state;
mod usage_grok;
mod usage_instances;
mod usage_muse;
mod usage_opencode;
mod usage_pi;
mod usage_pricing;
mod usage_records;
#[path = "usage/usage_scan_cache/mod.rs"]
mod usage_scan_cache;
mod usage_service;
mod usage_summary;
mod usage_transcript;
#[path = "vcs/vcs_automatic_fetch_interval.rs"]
mod vcs_automatic_fetch_interval;
mod vcs_branch;
#[path = "vcs/driver_registry.rs"]
mod vcs_driver_registry;
#[path = "vcs/vcs_project_config.rs"]
mod vcs_project_config;
mod vcs_status;
mod vcs_write;
mod watch_directory_replacements;
mod webhook_deliveries;
#[path = "scheduled_tasks/webhook_template.rs"]
mod webhook_template;
#[path = "process/windows_tcp_listeners.rs"]
mod windows_tcp_listeners;
#[path = "process/windows_verbatim_spawn.rs"]
mod windows_verbatim_spawn;
mod workflow_run;
mod workflows {
    #[path = "options.rs"]
    pub mod options;
    pub mod run_references;
    #[path = "triggers.rs"]
    pub mod triggers;
    pub mod workflow_agents;
    #[allow(clippy::module_inception)]
    pub mod workflows;
}
#[path = "workspace/host_drive_path.rs"]
mod host_drive_path;
#[path = "workspace/known_workspaces.rs"]
mod known_workspaces;
mod workspace;
#[path = "team/workspace_document.rs"]
mod workspace_document;
#[path = "workspace/workspace_paths.rs"]
mod workspace_paths;
mod worktree_thread_ids;
mod worktrees_directory;

use anyhow::{Context, bail};
use axum::Router;
use axum::serve::Listener;
use proxy::AppState;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

struct Args {
    node: String,
    entry: String,
    rest: Vec<String>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut parsed = Args {
        node: "node".into(),
        entry: "apps/server/src/bin.ts".into(),
        rest: Vec::new(),
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--node" => parsed.node = args.next().context("--node needs a value")?,
            "--node-entry" => parsed.entry = args.next().context("--node-entry needs a value")?,
            _ => parsed.rest.push(arg),
        }
    }
    Ok(parsed)
}

fn main() -> anyhow::Result<()> {
    // Before anything starts a thread or reads the arguments as text: the launcher replaces
    // this process with a command that is not ortresd's own.
    let mut raw = std::env::args_os().skip(1);
    if raw
        .next()
        .is_some_and(|first| first == process::new_session::NEW_SESSION_ARGUMENT)
    {
        std::process::exit(process::new_session::run_new_session(raw));
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some(process::agent_guard::AGENT_GUARD_ARGUMENT) {
        std::process::exit(process::agent_guard::run_agent_guard());
    }
    if let Some(requested) = attach::requested(&argv) {
        let result = requested
            .map_err(anyhow::Error::from)
            .and_then(|()| runtime()?.block_on(close_agents_after(run_attach())));
        // Exit here: a blocking stdin read would keep the runtime from dropping.
        let code = match result {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Error: {error:#}");
                error
                    .downcast_ref::<attach::Error>()
                    .map_or(1, attach::Error::exit_code)
            }
        };
        std::process::exit(code);
    }
    if argv.first().map(String::as_str) == Some("__process-launcher") {
        std::process::exit(process::process_launcher_worker::run_process_launcher());
    }
    let args = parse_args(argv.into_iter())?;
    runtime()?.block_on(close_agents_after(run(args)))
}

async fn close_agents_after<T>(serving: impl std::future::Future<Output = T>) -> T {
    let result = serving.await;
    close_agents().await;
    result
}

/// An agent that does not end must not keep this process, so the wait has a limit.
async fn close_agents() {
    let closed = acp_registry_host::close_all();
    if tokio::time::timeout(std::time::Duration::from_secs(10), closed)
        .await
        .is_err()
    {
        tracing::warn!("agents were still running when ortresd stopped");
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()
}

/// What ortresd sets up before the Node server reports its listener: the
/// loopback port Node serves on, the secret, and ortresd's internal listener.
struct Prepared {
    internal_port: u16,
    secret: String,
    ortresd_url: String,
    vcs: Arc<vcs_branch::VcsState>,
    lifecycle: server_lifecycle_events::ServerLifecycleEvents,
    tables: Arc<owned_tables::OwnedTables>,
    read_store: Arc<std::sync::OnceLock<Arc<db::Store>>>,
    servers: tokio::task::JoinSet<std::io::Result<()>>,
}

async fn prepare() -> anyhow::Result<Prepared> {
    let internal_port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let secret = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let ortresd_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ortresd_url = internal::url(ortresd_listener.local_addr()?);
    let vcs = Arc::new(vcs_branch::VcsState::default());
    let lifecycle = server_lifecycle_events::layer();
    let tables = Arc::<owned_tables::OwnedTables>::default();
    let read_store = Arc::new(std::sync::OnceLock::new());
    let mut servers = tokio::task::JoinSet::new();
    servers.spawn(internal::serve(
        ortresd_listener,
        secret.clone(),
        vcs.clone(),
        lifecycle.clone(),
        tables.clone(),
        read_store.clone(),
    ));
    Ok(Prepared {
        internal_port,
        secret,
        ortresd_url,
        vcs,
        lifecycle,
        tables,
        read_store,
        servers,
    })
}

async fn run(args: Args) -> anyhow::Result<()> {
    let mut prepared = prepare().await?;
    let mut sidecar = sidecar::start(
        &args.node,
        &args.entry,
        &args.rest,
        prepared.internal_port,
        &prepared.secret,
        &prepared.ortresd_url,
    )
    .await?;
    let listen = sidecar.listen.clone();
    if listen.mtls {
        bail!("ortresd cannot serve local mTLS yet; run the Node server directly");
    }
    serve(&listen, &mut prepared).await?;
    tokio::select! {
        status = sidecar.child.wait() => {
            let status: std::process::ExitStatus = status?;
            close_agents().await;
            std::process::exit(status.code().unwrap_or(1));
        }
        Some(result) = prepared.servers.join_next() => {
            result??;
            bail!("a listener stopped");
        }
        _ = tokio::signal::ctrl_c() => {
            let _ = sidecar.child.kill().await;
        }
    }
    Ok(())
}

/// `ortresd --attach` (see `attach`): Node is started by the parent, which
/// feeds its stdout to our stdin; we serve until stdin closes.
async fn run_attach() -> anyhow::Result<()> {
    use std::io::Write;
    use tokio::io::AsyncBufReadExt;

    let mut prepared = prepare().await?;
    let header = attach::Header {
        internal_port: prepared.internal_port,
        ortresd_url: prepared.ortresd_url.clone(),
        secret: prepared.secret.clone(),
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", header.line())?;
    stdout.flush()?;
    drop(stdout);
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let listen = attach::read_listen(&mut lines).await?;
    let addresses = serve(&listen, &mut prepared).await?;
    let port = addresses.first().map_or(listen.port, SocketAddr::port);
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", attach::ready_line(port))?;
    stdout.flush()?;
    drop(stdout);
    tokio::select! {
        () = attach::until_closed(&mut lines) => {}
        Some(result) = prepared.servers.join_next() => {
            result??;
            bail!("a listener stopped");
        }
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

/// Everything after Node's listen line: point ortresd's methods at Node's
/// paths and open the public listeners, which run on `prepared.servers`.
/// Returns the addresses bound.
async fn serve(
    listen: &sidecar::Listen,
    prepared: &mut Prepared,
) -> anyhow::Result<Vec<SocketAddr>> {
    rpc_log::start(std::path::Path::new(&listen.state_dir));
    let vcs = prepared.vcs.clone();
    vcs.set_git(listen.git_command.clone());
    let collation_ported = ortres_fs::collation::set_node_locale(&listen.collation_locale);
    vcs.set_collation_ported(collation_ported);
    prepared
        .tables
        .set_location(listen.db_path.clone().into(), listen.migration_head);
    let db = prepared
        .read_store
        .get_or_init(|| {
            Arc::new(db::Store::new(
                listen.db_path.clone().into(),
                listen.migration_head,
            ))
        })
        .clone();
    let state = Arc::new(AppState {
        upstream_port: prepared.internal_port,
        secret: prepared.secret.clone(),
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        files: Arc::new(ortres_fs::metadata::MetadataHost {
            home: listen.home_dir.clone(),
            server: ortres_fs::metadata::ServerDirs {
                state_dir: listen.state_dir.clone().into(),
                secrets_dir: listen.secrets_dir.clone().into(),
                mtls_dir: listen.mtls_dir.clone().into(),
            },
        }),
        db,
        git: Arc::new(listen.git_command.clone()),
        collation_ported,
        settings: Arc::new(agent_sessions::SettingsSource {
            path: std::path::Path::new(&listen.state_dir).join("settings.json"),
            managed_policy: listen.managed_policy,
        }),
        marketplace: Arc::new(listen.marketplace.clone()),
        search_indexes: Arc::default(),
        content_indexes: Arc::default(),
        vcs,
        diff_previews: Arc::default(),
        acp_registry: Arc::new(acp_registry_catalog::AcpRegistryCatalog::new(
            std::path::Path::new(&listen.state_dir),
        )),
        lifecycle: prepared.lifecycle.clone(),
        tables: prepared.tables.clone(),
    });
    let app = Router::new()
        .fallback(proxy::handle)
        .with_state(state)
        .into_make_service_with_connect_info::<proxy::Peer>();

    let mut addresses = Vec::new();
    for listener in bind(listen.host.as_deref(), listen.port).await? {
        addresses.push(listener.local_addr()?);
        let listener = Filtered {
            inner: listener,
            private_only: listen.private_network_only,
        };
        prepared
            .servers
            .spawn(axum::serve(listener, app.clone()).into_future());
    }
    Ok(addresses)
}

async fn bind(host: Option<&str>, port: u16) -> anyhow::Result<Vec<TcpListener>> {
    if let Some(host) = host {
        return Ok(vec![TcpListener::bind((host, port)).await.map_err(
            |error| {
                anyhow::Error::new(error).context(attach::Error::Bind(format!(
                    "could not listen on {host}:{port}"
                )))
            },
        )?]);
    }
    let mut listeners = Vec::new();
    let mut last_error = None;
    for address in ["[::]", "0.0.0.0"] {
        match TcpListener::bind(format!("{address}:{port}")).await {
            Ok(listener) => listeners.push(listener),
            Err(error) => last_error = Some(error),
        }
    }
    if listeners.is_empty() {
        let error = last_error.map_or_else(|| "no address".to_string(), |e| e.to_string());
        return Err(
            attach::Error::Bind(format!("could not listen on port {port}: {error}")).into(),
        );
    }
    Ok(listeners)
}

struct Filtered {
    inner: TcpListener,
    private_only: bool,
}

impl Listener for Filtered {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, peer) = Listener::accept(&mut self.inner).await;
            let allowed = !self.private_only
                || stream
                    .local_addr()
                    .is_ok_and(|local| net::accepts_private_network_connection(local, peer));
            if allowed {
                return (stream, peer);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Filtered>>
    for proxy::Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, Filtered>) -> Self {
        Self(*stream.remote_addr())
    }
}
#[path = "provider/acp/antigravity_child_work/mod.rs"]
mod antigravity_child_work;
#[path = "vcs/checkpoint_untracked_blobs/mod.rs"]
mod checkpoint_untracked_blobs;
mod cli;
#[path = "forge/source_control_gitlab/server_git_lab_issue_json/decode_label_events_json.rs"]
mod decode_label_events_json;
mod environment_theme;
mod keybindings_file;
#[path = "workspace/layout_command_approval_writes.rs"]
mod layout_command_approval_writes;
#[path = "workspace/layout_command_approvals.rs"]
mod layout_command_approvals;
mod milestones;
mod os_jank;
#[path = "terminal/output_protocol.rs"]
mod output_protocol;
mod process;
#[path = "forge/source_control_azure_devops/server_azure_dev_ops_diff.rs"]
mod server_azure_dev_ops_diff;
#[path = "forge/source_control_core/server_diff_file_revisions.rs"]
mod server_diff_file_revisions;
#[path = "forge/secret_provider_core/server_driver.rs"]
mod server_driver;
#[path = "forge/source_control_forgejo/server_forgejo_issue_json.rs"]
mod server_forgejo_issue_json;
#[path = "forge/source_control_forgejo/server_forgejo_pull_request_json.rs"]
mod server_forgejo_pull_request_json;
#[path = "forge/source_control_forgejo/server_forgejo_pull_requests.rs"]
mod server_forgejo_pull_requests;
#[path = "forge/source_control_gitlab/server_git_lab_change_request_template.rs"]
mod server_git_lab_change_request_template;
#[path = "forge/source_control_gitlab/server_git_lab_issue_json/mod.rs"]
mod server_git_lab_issue_json;
#[path = "forge/source_control_gitlab/server_git_lab_merge_requests.rs"]
mod server_git_lab_merge_requests;
#[path = "forge/source_control_core/server_issue_tracker.rs"]
mod server_issue_tracker;
#[path = "forge/source_control_core/server_pull_request_checks.rs"]
mod server_pull_request_checks;
#[path = "forge/source_control_core/server_pull_request_provider/mod.rs"]
mod server_pull_request_provider;
#[path = "forge/secret_provider_core/server_secret_resolver.rs"]
mod server_secret_resolver;
#[path = "forge/source_control_tanstack_source/server_tan_stack_source_auth_status.rs"]
mod server_tan_stack_source_auth_status;
#[path = "service_launcher/mod.rs"]
mod service_launcher;
#[path = "forge/secret_provider_core/shared_definition.rs"]
mod shared_definition;
#[path = "triage/triage_prompt.rs"]
mod triage_prompt;
mod usage;
#[path = "scheduled_tasks/webhook_filter.rs"]
mod webhook_filter;
mod zip_archive;
mod text_generation {
    pub mod antigravity_text_generation;
    pub mod claude_text_generation;
    pub mod codex_text_generation;
    #[path = "text_generation_presets.rs"]
    pub mod text_generation_presets;
    #[path = "text_generator_drivers.rs"]
    pub mod text_generator_drivers;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod attach_serve_tests {
    use super::*;
    use axum::http::HeaderMap;

    /// `serve()` in front of a fake Node: a forwarded GET reaches it carrying
    /// the sidecar secret, as Node's `isSidecarRequest` expects.
    #[tokio::test]
    async fn attach_serve_forwards_to_the_upstream_with_the_sidecar_header() -> anyhow::Result<()> {
        let upstream = TcpListener::bind("127.0.0.1:0").await?;
        let upstream_port = upstream.local_addr()?.port();
        let fake_node = Router::new().fallback(|headers: HeaderMap| async move {
            headers
                .get(net::SIDECAR_HEADER)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("missing")
                .to_string()
        });
        tokio::spawn(axum::serve(upstream, fake_node).into_future());

        let home = tempfile::tempdir()?;
        let dir = home.path().to_string_lossy().replace('\\', "/");
        let listen = sidecar::Listen::parse(&format!(
            r#"ORTRES_SIDECAR_LISTEN {{"host":"127.0.0.1","port":0,"privateNetworkOnly":false,"mtls":false,"homeDir":"{dir}","stateDir":"{dir}/u","secretsDir":"{dir}/u/secrets","mtlsDir":"{dir}/u/mtls","dbPath":"{dir}/u/state.sqlite","migrationHead":1,"gitCommand":null,"collationLocale":"en-US","managedPolicy":false,"marketplaceLibraryDir":"{dir}/library","marketplaceCatalog":null}}"#
        ))
        .context("listen line")?;
        let mut prepared = prepare().await?;
        prepared.internal_port = upstream_port;
        let addresses = serve(&listen, &mut prepared).await?;
        let address = addresses.first().context("a public listener")?;
        assert!(address.ip().is_loopback());

        let body = reqwest::Client::builder()
            .no_proxy()
            .build()?
            .get(format!("http://{address}/some/path?x=1"))
            .send()
            .await?
            .text()
            .await?;
        assert_eq!(body, prepared.secret);
        Ok(())
    }
}
