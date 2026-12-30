mod device_eas_account;
mod device_simlock_identity;
mod device_test_host;
mod server_settings_codec;
mod settings_secrets;
mod source_control {
    pub mod built_in_drivers;
    pub mod server_source_control_host;
    pub mod source_control_definitions;
    pub mod source_control_discovery;
    pub mod source_control_host_secrets;
    pub mod source_control_provider_registry;
    pub mod source_control_repository_service;
    pub mod source_control_rpc;
    pub mod source_control_services;
    pub mod source_control_sign_in;
    pub mod test_drivers;
    #[cfg(test)]
    #[path = "../../../ortres-forge/src/source_control/test_host.rs"]
    pub mod test_host;
    pub mod thread_pull_requests;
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
mod acp_registry_management;
mod acp_registry_routes;
mod peer {
    pub mod link_thread_http;
    pub mod peer_client_pairing;
    pub mod peer_forwarding;
    pub mod peer_link_requests;
    pub mod peer_links;
    pub mod peer_mcp_client;
    pub mod peer_thread_relay;
    pub mod remote_delegation;
    pub mod rpc;
}
mod server_prepare_triage;
mod server_probe;
mod server_runtime_startup;
mod server_runtime_state;
mod policy {
    pub mod managed_limits;
    pub mod managed_policy;
    pub mod managed_providers;
}
mod mcp {
    pub mod acp_commands;
    pub mod advertised_json_schema;
    pub mod caller;
    pub mod delegated_task_modes;
    pub mod event_webhooks;
    pub mod http_server;
    pub mod link_origin;
    pub mod linked_call;
    pub mod mcp_invocation_context;
    pub mod mcp_server_instructions;
    pub mod mcp_session_registry;
    pub mod mcp_tool_access;
    pub mod mcp_webhook_transport;
    pub mod messages;
    pub mod orchestrator_mcp_service;
    pub mod preview_automation_broker;
    pub mod sessions;
    pub mod stateless;
    pub mod teammate_send;
    pub mod thread_access;
    pub mod thread_metadata_mcp_service;
    pub mod tool_handler;
    pub mod tool_listing;
    pub mod tool_table;
    pub mod without_node;
    pub mod toolkits {
        pub mod attachment {
            pub mod handlers;
        }
        pub mod device {
            pub mod handlers;
        }
        pub mod environment {
            pub mod handlers;
        }
        pub mod html {
            pub mod handlers;
        }
        pub mod issues {
            pub mod handlers;
        }
        pub mod message {
            pub mod handlers;
        }
        pub mod orchestrator {
            pub mod handlers;
        }
        pub mod preview {
            pub mod handlers;
            pub mod input;
            mod recording;
            mod snapshot;
        }
        pub mod preview_controls {
            pub mod handlers;
        }
        pub mod pull_requests {
            mod create;
            pub mod handlers;
            mod read;
        }
        pub mod project {
            pub mod handlers;
            mod launch;
            pub mod ports;
            pub mod tools;
        }
        pub mod tasks {
            pub mod handlers;
        }
        pub mod team {
            pub mod handlers;
            pub mod host;
        }
        pub mod theme {
            pub mod handlers;
        }
        pub mod thread {
            pub mod handlers;
        }
        pub mod tool_search {
            pub mod handlers;
        }
        pub mod workflow {
            pub mod handlers;
        }
        pub mod worktree {
            pub mod handlers;
        }
    }
    pub mod worktree_mcp_service;
}
mod environment {
    pub mod remote_open_targets;
    pub mod server_environment;
}
mod agent_profiles {
    pub mod agent_profile_service;
}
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
mod assets_persist_chat_attachments;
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
#[path = "auth/replay_markers.rs"]
mod auth_replay_markers;
#[path = "auth/server_secret_store.rs"]
mod auth_server_secret_store;
#[path = "auth/session_tokens.rs"]
mod auth_session_tokens;
#[path = "auth/transport_security.rs"]
mod auth_transport_security;
pub(crate) use ortres_forge::auth_utils;
mod cloud {
    pub mod boot_service;
    pub mod cli_credential;
    pub mod cloud_link;
    #[path = "config.rs"]
    pub mod config;
    pub mod connect_credentials;
    pub mod connect_owner;
    pub mod connect_reachability;
    #[path = "environment_keys.rs"]
    pub mod environment_keys;
    pub mod link_checks;
    pub mod link_state;
    pub mod live_tunnel;
    #[path = "managed_endpoint_runtime/mod.rs"]
    pub mod managed_endpoint_runtime;
    pub mod node_self_update;
    pub mod npm_release;
    pub mod pinned_runtime;
    pub mod public_config;
    #[path = "pinned_runtime/published_archive.rs"]
    pub mod published_archive;
    #[path = "relay_client_ledger.rs"]
    pub mod relay_client_ledger;
    #[path = "relay_client_rpc.rs"]
    pub mod relay_client_rpc;
    pub mod relay_proof;
    pub mod relay_response;
    pub mod self_update;
    pub mod service_launcher_client;
    pub mod service_preflight;
    #[path = "service_protocol.rs"]
    pub mod service_protocol;
    #[path = "service_selection_lock.rs"]
    pub mod service_selection_lock;
    pub mod tunnel_startup;
    pub mod update_handoff;
    #[path = "user_manager_oom.rs"]
    pub mod user_manager_oom;
}
mod checkpoint_authored_paths;
use ortres_store::checkpoint_context;
mod checkpoint_diff;
mod checkpoint_rollback;
mod checkpoint_service;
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
mod database_storage_host;
mod db;
mod desktop_update {
    pub mod desktop_app_update;
    #[path = "desktop_update_marker.rs"]
    pub mod desktop_update_marker;
}
mod device;
mod diff_contents;
mod fetch_client;
mod file_search;
mod forge_without_node;
pub(crate) use ortres_forge::forge;
pub(crate) use ortres_forge::git;
mod git_branch_run;
pub(crate) use ortres_forge::git_command_error;
pub(crate) use ortres_forge::git_execute;
pub(crate) use ortres_forge::git_failure_detail;
pub(crate) use ortres_forge::git_failure_reason;
#[path = "git/git_commit_staging.rs"]
mod git_commit_staging;
#[path = "git/git_prepare_pull_request_inputs.rs"]
mod git_prepare_pull_request_inputs;
#[path = "git/git_prepare_pull_request_thread.rs"]
mod git_prepare_pull_request_thread;
mod git_pull;
mod git_pull_run;
mod git_ref_run;
#[path = "git/git_resolve_pull_request.rs"]
mod git_resolve_pull_request;
#[path = "git/git_run_stacked_action.rs"]
mod git_run_stacked_action;
#[path = "git/git_stacked_pull_request.rs"]
mod git_stacked_pull_request;
#[path = "git/git_stacked_push.rs"]
mod git_stacked_push;
mod git_switch_ref;
mod git_switch_ref_run;
mod git_without_node;
#[path = "git/git_workflow_service.rs"]
mod git_workflow_service;
mod git_worktree_add;
mod git_worktree_base_run;
mod git_worktree_remove;
mod git_worktree_run;
#[path = "guest/guest_attachments.rs"]
mod guest_attachments;
#[path = "guest/guest_share_rpc.rs"]
mod guest_share_rpc;
#[path = "guest/guest_share_service/mod.rs"]
mod guest_share_service;
#[path = "guest/guest_view.rs"]
mod guest_view;
mod html_render;
mod http_cors;
mod http_without_node;
mod ignore_patterns;
mod image_mime;
mod inference;
#[path = "inference/inference_image_verdicts.rs"]
mod inference_image_verdicts;
#[path = "inference/inference_stops.rs"]
mod inference_stops;
mod internal;
#[path = "guest/node_guest_shares.rs"]
mod node_guest_shares;
pub(crate) use ortres_forge::iso;
mod keybinding_shortcut;
mod keybinding_when;
mod keybindings_config;
mod legacy_server_owner;
mod lenient_json;
#[path = "git/link_created_pull_request.rs"]
mod link_created_pull_request;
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
#[cfg(debug_assertions)]
mod model_text;
mod mcp_apps {
    pub mod mcp_app_model_context;
    pub mod mcp_app_requests;
    #[path = "mcp_app_rpc.rs"]
    pub mod mcp_app_rpc;
    #[path = "mcp_app_snapshot.rs"]
    pub mod mcp_app_snapshot;
    pub mod mcp_sign_in;
}
#[path = "process/external_launcher/mod.rs"]
mod external_launcher;
#[path = "mcp/toolkits/attachment/input.rs"]
mod mcp_attachment_input;
mod mcp_tools;
mod methods;
mod nested_defect;
mod net;
mod no_copy_on_write;
pub(crate) use ortres_forge::node_calls;
mod node_dispatch;
mod node_settings;
#[path = "process/non_blocking_spawner.rs"]
mod non_blocking_spawner;
use ortres_store::older_settled;
mod orchestration_get_native_child_work;
mod orchestration_get_worktree_thread_ids;
mod orchestration_subscribe_prompt_suggestion;
mod orchestration_thread_search;
mod orchestration_thread_stop;
mod orchestration_worker_schedule;
#[cfg(test)]
mod orchestration_writes;
mod orchestrator_host_ports;
mod orchestrator_runtime;
mod owned_tables;
#[path = "auth/payload_signer.rs"]
mod payload_signer;
#[path = "preview/pdf_document_navigation.rs"]
mod pdf_document_navigation;
mod peer_links;
mod plugins;
mod pr_linked_threads;
#[path = "preview/preview_agent_activity.rs"]
mod preview_agent_activity;
pub(crate) use ortres_forge::process_runner;
#[path = "preview/server_browser_contexts.rs"]
mod server_browser_contexts;
#[path = "process/spawn_worker/mod.rs"]
mod spawn_worker;
mod project {
    pub mod agent_session_import_rpc;
    pub mod agent_session_importer;
    pub mod agent_session_routes;
    pub mod agent_session_scanner;
    #[path = "git_clone_progress.rs"]
    pub mod git_clone_progress;
    pub mod managed_project_folders;
    pub mod node_projects;
    pub mod project_clone_git;
    pub mod project_clone_host;
    pub mod project_clone_node;
    pub mod project_clone_rpc;
    #[path = "project_clone_tracker.rs"]
    pub mod project_clone_tracker;
    pub mod project_enrichment_service;
    pub mod project_favicon_resolver;
    pub mod project_publish_git;
    pub mod project_service;
    pub mod project_setup_script_runner;
    pub mod repository_identity;
    pub mod run_finalization_projects;
    pub mod scratch_thread_promotion;
    pub mod scratch_thread_promotion_rpc;
    #[path = "t3_project_file_loader.rs"]
    pub mod t3_project_file_loader;
    pub mod thread_workspace_root;
    pub mod worktree_container;
}
mod project_shells;
mod preview {
    pub mod desktop_browser_channel;
    #[path = "devtools_browser/mod.rs"]
    pub mod devtools_browser;
    #[path = "manager/mod.rs"]
    pub mod manager;
    pub mod own_server_browser;
    pub mod port_scanner;
    #[path = "preview_browser/mod.rs"]
    pub mod preview_browser;
    #[path = "preview_browser_host.rs"]
    pub mod preview_browser_host;
    pub mod profiles_rpc;
    pub mod reported_profiles;
    #[path = "server_browser/mod.rs"]
    pub mod server_browser;
    #[path = "server_browser_page/mod.rs"]
    pub mod server_browser_page;
    #[path = "session_control.rs"]
    pub mod session_control;
    pub mod sessions_rpc;
}
mod provider_install;
#[path = "provider/provider_installation_gate.rs"]
mod provider_installation_gate;
mod provider_reset_credit;
mod provider_sign_in;
mod server_update_provider;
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
    #[path = "codex_chat_gpt_auth/mod.rs"]
    pub mod codex_chat_gpt_auth;
    #[path = "codex_managed_token_protocol.rs"]
    pub mod codex_managed_token_protocol;
    #[path = "codex_model_catalog.rs"]
    pub mod codex_model_catalog;
    #[path = "harness_discovery/mod.rs"]
    pub mod harness_discovery;
    pub mod drivers {
        #[path = "antigravity_driver/mod.rs"]
        pub mod antigravity_driver;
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
        pub mod codex_driver_env;
        pub mod codex_managed_provider;
        pub mod codex_usage;
        #[cfg(test)]
        pub mod idle_adapter;
    }
    #[path = "acp_registry_sessions.rs"]
    pub mod acp_registry_sessions;
    pub mod antigravity_adapter_v2;
    pub mod antigravity_auth;
    pub mod antigravity_browser_helper;
    pub mod antigravity_installation;
    pub mod antigravity_provider;
    pub mod built_in_auth;
    pub mod built_in_drivers;
    pub mod claude_adapter_v2;
    pub mod claude_code_model_routes;
    pub mod claude_provider;
    pub mod codex_adapter_v2;
    pub mod codex_app_server_client_factory;
    pub mod codex_chat_gpt_handoff;
    pub mod codex_fallback_instructions;
    pub mod codex_gateway;
    pub mod codex_installation;
    pub mod codex_managed_home;
    pub mod codex_managed_runtime;
    pub mod codex_managed_token_broker;
    pub mod codex_provider;
    pub mod codex_usage_limits;
    #[path = "document_text.rs"]
    pub mod document_text;
    pub mod errors;
    #[path = "event_ndjson_logger/mod.rs"]
    pub mod event_ndjson_logger;
    pub mod managed_chat_gpt_token;
    pub mod managed_release;
    pub mod model_manifest;
    #[path = "project_settings_override_sweep.rs"]
    pub mod project_settings_override_sweep;
    #[path = "provider_auth_rpc.rs"]
    pub mod provider_auth_rpc;
    #[path = "provider_auth_service.rs"]
    pub mod provider_auth_service;
    #[path = "provider_compatibility.rs"]
    pub mod provider_compatibility;
    pub mod provider_credential_store;
    pub mod provider_host_live;
    pub mod provider_installation;
    #[path = "provider_installation_rpc.rs"]
    pub mod provider_installation_rpc;
    pub mod provider_instance_registry;
    pub mod provider_instance_registry_hydration;
    pub mod provider_instance_registry_mutator;
    #[path = "provider_maintenance_command_coordinator.rs"]
    pub mod provider_maintenance_command_coordinator;
    pub mod provider_maintenance_runner;
    pub mod provider_orchestration_adapter_infrastructure;
    pub mod provider_registry;
    #[path = "provider_status_cache.rs"]
    pub mod provider_status_cache;
    pub mod provider_turn_start_auth;
    #[path = "provider_workspace_id.rs"]
    pub mod provider_workspace_id;
    pub mod runtime_hold;
    pub mod session_members;
    #[path = "unavailable_provider_snapshot.rs"]
    pub mod unavailable_provider_snapshot;
    #[path = "user_input_attachments.rs"]
    pub mod user_input_attachments;
}
mod provider_chatgpt_handoff_subscribe;
mod provider_chatgpt_reconnect_profile;
mod proxy;
#[cfg(test)]
mod read_rpc_golden_tests;
mod pull_request {
    pub mod pull_request_change_breakdown;
    pub mod pull_request_provider_registry;
    pub mod pull_request_read_cache;
    #[path = "pull_request_review_guide_normalize.rs"]
    pub mod pull_request_review_guide_normalize;
    #[path = "pull_request_review_position.rs"]
    pub mod pull_request_review_position;
    pub mod pull_request_sync_key;
    pub mod pull_request_target;
    pub mod pull_request_tools;
    pub mod pull_request_watch_service;
    pub mod pull_request_service {
        pub mod azure_devops_api;
        pub mod bitbucket_api;
        pub mod caller_context;
        pub mod cursor_origin_api;
        pub mod detail_cache;
        pub mod effect_cache;
        pub mod filter_options_limit;
        pub mod forge_adapters;
        pub mod forgejo_api;
        pub mod gitcafe_api;
        pub mod github_api;
        pub mod github_reads;
        pub mod github_writes;
        pub mod gitlab_api;
        pub mod live;
        pub mod live_listings;
        pub mod live_writes;
        pub mod preview_uncached;
        pub mod provider_api;
        pub mod provider_call;
        pub mod pull_request_merge_event;
        pub mod pull_request_rpc;
        pub mod read_repository;
        pub mod reference_key;
        pub mod refresh_after_turn;
        pub mod revalidate;
        pub mod tanstack_source_api;
        pub mod update_comment;
        pub mod verdict_labels;
    }
    pub mod pull_request_review_guide_input;
    pub mod pull_request_review_guide_service;
}
#[path = "pull_request/pull_request_viewed_files.rs"]
mod pull_request_viewed_files;
#[path = "git/refresh_pushed_pull_requests.rs"]
mod refresh_pushed_pull_requests;
use pull_request::pull_request_service::live::guides as review_guides;
mod relay {
    pub mod agent_awareness_relay;
}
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
mod rpc_call_scopes;
mod rpc_initial_items;
mod rpc_log;
mod rpc_scopes;
mod scheduled_tasks;
mod scheduling {
    #[path = "scheduler.rs"]
    pub mod scheduler;
}
mod server_activation;
mod server_discover_inference_servers;
pub(crate) use ortres_forge::server_azure_cli_launcher;
mod server_get_storage_cleanup_report;
mod server_get_thread_inference_stop;
#[path = "git/server_git_workflow.rs"]
mod server_git_workflow;
mod server_keybindings;
mod server_lifecycle_events;
mod server_list_text_generator_models;
mod server_methods;
mod server_refresh_usage_rates;
mod server_run_storage_cleanup;
mod server_settings;
mod server_update_settings;
pub(crate) use ortres_forge::server_source_control_host;
pub(crate) use ortres_forge::server_source_control_provider;
mod settings_models;
mod settings_nested;
mod settings_plain;
pub(crate) use ortres_forge::settings_secret_value;
mod shared_file_turn;
mod shell_open_in_editor;
mod shell_snapshot_rpcs;
mod shutdown;
mod sidecar;
mod socket;
mod socket_e2ee;
mod startup_access;
mod stored_thread_search;
mod speech {
    pub mod cloud_speech;
    pub mod custom_words;
    pub mod filler_words;
    pub mod local_speech;
    pub mod model;
    pub mod model_store;
    pub mod native;
    #[path = "platform.rs"]
    pub mod platform;
    pub mod post_processing;
    pub mod request;
}
#[path = "vcs/checkout_cloner.rs"]
mod checkout_cloner;
#[path = "usage/codex_usage_history.rs"]
mod codex_usage_history;
#[path = "environment/direct_endpoints.rs"]
mod direct_endpoints;
#[path = "vcs/remove_empty_directory.rs"]
mod remove_empty_directory;
mod server_config_parts;
#[path = "environment/server_environment_label.rs"]
mod server_environment_label;
#[path = "environment/server_environment_machine.rs"]
mod server_environment_machine;
mod server_get_config;
mod server_providers;
mod server_refresh_providers;
#[path = "environment/stale_while_revalidate.rs"]
mod stale_while_revalidate;
mod agent_assets {
    pub mod agent_assets_scanner;
    pub mod rpc;
    pub mod skill_library;
}
mod storage_cleanup;
#[path = "utils/subscribe_before_snapshot.rs"]
mod subscribe_before_snapshot;
mod subscribe_server_config;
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
#[path = "terminal/host.rs"]
mod terminal_host;
mod terminal_process;
#[path = "terminal/processes.rs"]
mod terminal_processes;
#[path = "terminal/pty.rs"]
mod terminal_pty;
mod terminal_sanitize;
mod terminal_sequence;
#[path = "terminal/session.rs"]
mod terminal_session;
#[path = "terminal/shell.rs"]
mod terminal_shell;
mod terminal_wire;
mod terminal_without_node;
#[cfg(test)]
#[path = "git/test_git_workflow.rs"]
mod test_git_workflow;
#[cfg(test)]
#[path = "../../ortres-shared/src/test_program.rs"]
mod test_program;
#[cfg(test)]
#[path = "git/test_task_folder_git.rs"]
mod test_task_folder_git;
mod texts_without_node;
mod thread_management_input;
mod thread_projection_rpcs;
mod thread_search_rpcs;
use ortres_store::thread_titles;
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
mod usage_state;
mod usage_summary;
mod usage_transcript;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod usage_warm_tests;
#[path = "vcs/vcs_automatic_fetch_interval.rs"]
mod vcs_automatic_fetch_interval;
mod vcs_branch;
#[path = "vcs/checkpoint_store.rs"]
mod vcs_checkpoint_store;
#[path = "vcs/driver_registry.rs"]
mod vcs_driver_registry;
#[path = "vcs/vcs_project_config.rs"]
mod vcs_project_config;
#[path = "vcs/vcs_pull.rs"]
mod vcs_pull;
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
mod workflows {
    pub mod host;
    #[path = "options.rs"]
    pub mod options;
    pub mod run_references;
    pub mod step_services;
    #[path = "triggers.rs"]
    pub mod triggers;
    pub mod workflow;
    pub mod workflow_agent_links;
    pub mod workflow_agent_threads;
    pub mod workflow_agents;
    pub mod workflow_engine;
    pub mod workflow_forge;
    pub mod workflow_runtime;
    pub mod workflow_store;
    #[allow(clippy::module_inception)]
    pub mod workflows;
}
#[path = "workspace/known_workspaces.rs"]
mod known_workspaces;
mod workflows_answer;
mod workflows_cancel;
mod workflows_counts;
mod workflows_delete_definition;
mod workflows_get;
mod workflows_get_definition;
mod workflows_resume;
mod workflows_rpc;
mod workflows_save_definition;
mod workflows_subscribe;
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
    if argv.first().map(String::as_str) == Some(provider::managed_chat_gpt_token::ARGUMENT) {
        std::process::exit(provider::managed_chat_gpt_token::run(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some(provider::antigravity_browser_helper::ARGUMENT) {
        std::process::exit(provider::antigravity_browser_helper::run(&argv[1..]));
    }
    #[cfg(debug_assertions)]
    if argv.first().map(String::as_str) == Some(model_text::ARGUMENT) {
        std::process::exit(model_text::main());
    }
    if mcp::acp_commands::is_command(argv.first()) {
        std::process::exit(mcp::acp_commands::run(&argv));
    }
    if argv.first().map(String::as_str) == Some(device::agent_device_launcher::ARGUMENT) {
        std::process::exit(device::agent_device_launcher::run(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some(without_node::no_name_agent::ARGUMENT) {
        std::process::exit(without_node::no_name_agent::run());
    }
    if let Some(requested) = attach::requested(&argv) {
        let mut held = None;
        let result = requested
            .and_then(|options| {
                held = options.lock.as_deref().map(attach::hold_lock).transpose()?;
                Ok(())
            })
            .map_err(anyhow::Error::from)
            // After a stop request the blocking read of stdin goes on.
            .and_then(|()| {
                let serving = close_agents_after(run_attach());
                shutdown::run_to_end(runtime()?, serving, shutdown::RUNTIME_GRACE)
            });
        let code = match result {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Error: {error:#}");
                error
                    .downcast_ref::<attach::Error>()
                    .map_or(1, attach::Error::exit_code)
            }
        };
        // Until here, so nothing of this server still writes when the next one gets the lock.
        drop(held);
        std::process::exit(code);
    }
    if argv.first().map(String::as_str) == Some("__process-launcher") {
        std::process::exit(process::process_launcher_worker::run_process_launcher());
    }
    if let Some(code) = command_line::run_internal(&argv) {
        std::process::exit(code);
    }
    if let Some(args) = command_line::taken(&argv, &ortres_shared::host_process::executable_path())
    {
        std::process::exit(command_line::main(args));
    }
    if argv.first().map(String::as_str) == Some(without_node::ARGUMENT) {
        std::process::exit(without_node::main(argv));
    }
    let args = parse_args(argv.into_iter())?;
    let serving = close_agents_after(run(args));
    shutdown::run_to_end(runtime()?, serving, shutdown::RUNTIME_GRACE)
}

async fn close_agents_after<T>(serving: impl std::future::Future<Output = T>) -> T {
    let result = serving.await;
    close_agents().await;
    result
}

/// How long half-made task folders have to be put back. The desktop app ends ortresd 5 s after it
/// asked it to stop. One that takes longer stays recorded in `task_folders` with what it holds, as
/// after a killed Node, whose storage cleanup lists folders that no thread uses.
const PUT_BACK_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

/// An agent that does not end must not keep this process, so the wait has a limit.
async fn close_agents() {
    let closed = async {
        let engines = inference::local_engine_manager::LOCAL_ENGINES.get();
        let devices = device::device_service::live::DEVICES.get();
        tokio::join!(
            async {
                // The threads settle before their agents are taken away.
                workflows::host::WORKFLOWS.close().await;
                orchestrator_runtime::run::stop().await;
                tokio::join!(
                    acp_registry_host::close_all(),
                    orchestrator_runtime::node_cursor::close_all(),
                    orchestrator_runtime::node_muse::close_all()
                );
            },
            auth::owner::close_connect(),
            provider_sign_in::close_all(),
            server_update_provider::close(),
            project::project_clone_host::PROJECT_CLONES.close(),
            review_guides::REVIEW_GUIDES.close(),
            terminal_rpc::TERMINALS.shutdown(),
            preview::own_server_browser::close(),
            plugins::close(),
            async {
                if let Some(engines) = engines {
                    engines.close().await;
                }
            },
            async {
                if let Some(devices) = devices {
                    devices.close().await;
                }
            },
            async {
                if !workspace::workspace_lease::ENDING
                    .close(PUT_BACK_GRACE)
                    .await
                {
                    tracing::warn!("a change to a worktree was still running when ortresd stopped");
                }
            }
        )
    };
    let limit = shutdown::within(
        std::time::Duration::from_secs(10),
        std::time::Duration::from_millis(300),
    );
    if tokio::time::timeout(limit, closed).await.is_err() {
        tracing::warn!("agents were still running when ortresd stopped");
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    let builder = builder.enable_all();
    // On Windows tokio reads a child's pipes on blocking threads; each agent holds two, so the
    // default pool leaves room for SQLite and file work.
    #[cfg(not(windows))]
    let builder = builder.max_blocking_threads(8);
    builder.build()
}

/// What ortresd sets up before the Node server reports its listener: the
/// loopback port Node serves on, the secret, and ortresd's internal listener.
struct Prepared {
    internal_port: u16,
    socket: socket::Behind,
    secret: String,
    ortresd_url: String,
    vcs: Arc<vcs_branch::VcsState>,
    lifecycle: server_lifecycle_events::ServerLifecycleEvents,
    tables: Arc<owned_tables::OwnedTables>,
    read_store: Arc<std::sync::OnceLock<Arc<db::Store>>>,
    background: Arc<background::background_policy::live_policy::LivePolicy>,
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
    let background = background::background_policy::live_policy::LivePolicy::new();
    let mut servers = tokio::task::JoinSet::new();
    servers.spawn(internal::serve(
        ortresd_listener,
        secret.clone(),
        vcs.clone(),
        lifecycle.clone(),
        tables.clone(),
        read_store.clone(),
        background.clone(),
    ));
    Ok(Prepared {
        internal_port,
        socket: socket::Behind::Node,
        secret,
        ortresd_url,
        vcs,
        lifecycle,
        tables,
        read_store,
        background,
        servers,
    })
}

async fn run(args: Args) -> anyhow::Result<()> {
    let mut stop = shutdown::StopRequests::new()?;
    let mut prepared = prepare().await?;
    let mut node = sidecar::spawn(
        &args.node,
        &args.entry,
        &args.rest,
        prepared.internal_port,
        &prepared.secret,
        &prepared.ortresd_url,
    )?;
    let ended = tokio::select! {
        ended = Box::pin(beside_node(&mut node, &mut prepared)) => ended.map(Some),
        () = stop.next() => Ok(None),
    };
    auth::cli_channel::close();
    auth::owner::begin_stop();
    if let Ok(Some(status)) = &ended {
        stop.exit_when_asked_again(terminal_rpc::TERMINALS.stop_now());
        close_agents().await;
        std::process::exit(status.code().unwrap_or(1));
    }
    if shutdown::stop_node(&mut node, shutdown::NODE_GRACE, stop.next()).await {
        terminal_rpc::TERMINALS.stop_now().await;
        std::process::exit(shutdown::STOPPED_CODE);
    }
    stop.exit_when_asked_again(terminal_rpc::TERMINALS.stop_now());
    ended.map(|_| ())
}

/// Serves until Node ends, whose status it returns, or a listener of ortresd fails.
async fn beside_node(
    node: &mut tokio::process::Child,
    prepared: &mut Prepared,
) -> anyhow::Result<std::process::ExitStatus> {
    let listen = sidecar::listen(node).await?;
    listen.check_mtls(auth::owner::may_own())?;
    serve(&listen, prepared).await?;
    tokio::select! {
        status = node.wait() => Ok(status?),
        Some(result) = prepared.servers.join_next() => {
            result??;
            bail!("a listener stopped");
        }
    }
}

/// `ortresd --attach` (see `attach`): Node is started by the parent, which
/// feeds its stdout to our stdin; we serve until stdin closes.
async fn run_attach() -> anyhow::Result<()> {
    let mut stop = shutdown::StopRequests::new()?;
    let ended = tokio::select! {
        ended = Box::pin(attach_to_node()) => ended,
        () = stop.next() => Ok(()),
    };
    auth::cli_channel::close();
    auth::owner::begin_stop();
    stop.exit_when_asked_again(terminal_rpc::TERMINALS.stop_now());
    ended
}

async fn attach_to_node() -> anyhow::Result<()> {
    use std::io::Write;
    use tokio::io::AsyncBufReadExt;

    let mut prepared = prepare().await?;
    let header = attach::Header {
        internal_port: prepared.internal_port,
        ortresd_url: prepared.ortresd_url.clone(),
        secret: prepared.secret.clone(),
        mtls: auth::owner::may_own(),
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", header.line())?;
    stdout.flush()?;
    drop(stdout);
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let listen = attach::read_listen(&mut lines, header.mtls).await?;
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
    }
    Ok(())
}

/// `PreviewBrowser.layer`: its installs are shared, so that none is made twice.
fn preview_browser(listen: &sidecar::Listen) -> preview::preview_browser::PreviewBrowser {
    let state_dir = std::path::Path::new(&listen.state_dir);
    preview::preview_browser::make_preview_browser(
        preview::preview_browser::PreviewBrowserOptions {
            base_dir: state_dir.parent().unwrap_or(state_dir).to_owned(),
            release: None,
            wait: None,
        },
    )
}

/// `HtmlRender.layer`.
fn html_render(
    listen: &sidecar::Listen,
    browser: preview::preview_browser::PreviewBrowser,
    without_node: bool,
) -> html_render::HtmlRender {
    let state_dir = std::path::PathBuf::from(&listen.state_dir);
    let base_dir = state_dir.parent().unwrap_or(&state_dir);
    let own_browser = without_node.then(|| {
        let base_dir = base_dir.to_string_lossy().into_owned();
        html_render::own_browser::OwnBrowser::new(browser.clone(), base_dir)
    });
    let environment = ortres_shared::host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    html_render::HtmlRender::new(html_render::HtmlRenderInput {
        attachments_dir: state_dir.join("attachments"),
        server_dirs: ortres_fs::metadata::ServerDirs {
            secrets_dir: listen.secrets_dir.clone().into(),
            mtls_dir: listen.mtls_dir.clone().into(),
            state_dir,
        },
        no_sandbox: preview::preview_browser_host::sandbox_disabled(&environment),
        installed: Arc::new(move || {
            let browser = browser.clone();
            Box::pin(async move { browser.installed().await })
        }),
        own_browser,
        chrome: Arc::new(html_render::Chrome),
        proxy_host: Arc::new(html_render::public_proxy::SystemProxyHost),
    })
}

/// Everything after Node's listen line: point ortresd's methods at Node's
/// paths and open the public listeners, which run on `prepared.servers`.
/// Returns the addresses bound.
async fn serve(
    listen: &sidecar::Listen,
    prepared: &mut Prepared,
) -> anyhow::Result<Vec<SocketAddr>> {
    let state = make_state(listen, prepared).await?;
    open_listeners(listen, prepared, state).await
}

async fn make_state(
    listen: &sidecar::Listen,
    prepared: &Prepared,
) -> anyhow::Result<Arc<AppState>> {
    rpc_log::start(std::path::Path::new(&listen.state_dir));
    auth::upgrade_shadow::start(listen);
    preview::profiles_rpc::start(std::path::Path::new(&listen.state_dir)).await;
    let vcs = prepared.vcs.clone();
    vcs.set_git(listen.git_command.clone());
    storage_cleanup::live::set_git(listen.git_command.as_deref());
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
    // Under a managed policy Node keeps the installs.
    if !listen.managed_policy {
        let state_dir = std::path::Path::new(&listen.state_dir);
        let base_dir = state_dir.parent().unwrap_or(state_dir);
        provider_install::serve(Arc::clone(vcs.node()), base_dir.to_owned());
    }
    server_update_provider::serve(Arc::clone(vcs.node()));
    provider_reset_credit::serve(Arc::clone(vcs.node()));
    let secrets = secrets::secret_host::SECRETS.get_or_init(|| {
        Arc::new(secrets::secret_host::SecretHost::production(
            Arc::clone(vcs.node()),
            settings_reader(listen),
        ))
    });
    usage::usage_limit_sources_host::USAGE_LIMIT_SOURCES.get_or_init(|| {
        Arc::new(
            usage::usage_limit_sources_host::UsageLimitSourcesHost::production(
                Arc::clone(vcs.node()),
                prepared.background.clone(),
                Arc::clone(secrets),
            ),
        )
    });
    // Under a managed policy only Node knows the settings in force.
    let source_control = match (&listen.git_command, listen.managed_policy) {
        (Some(git), false) => {
            match Box::pin(source_control_services(listen, git.clone(), &vcs)).await {
                Ok(services) => {
                    vcs.set_repository_identities(Arc::clone(&services.repository_identities));
                    Some(Arc::new(services))
                }
                Err(error) => {
                    eprintln!("Source control stays with the Node server: {error:#}");
                    None
                }
            }
        }
        _ => None,
    };
    let repositories = match (&source_control, &listen.git_command) {
        (Some(services), Some(git)) => {
            let folder = std::env::current_dir()?.to_string_lossy().into_owned();
            let inputs = source_control::source_control_rpc::SourceControlStateInputs {
                node: Arc::clone(vcs.node()),
                vcs: Arc::clone(&vcs),
                git: git.clone(),
                cwd: folder,
                home: listen.home_dir.clone(),
            };
            let services = Arc::clone(services);
            match Box::pin(source_control::source_control_rpc::production(
                services, inputs,
            ))
            .await
            {
                Ok(state) => Some(Arc::new(state)),
                Err(error) => {
                    eprintln!("Repository methods stay with the Node server: {error}");
                    None
                }
            }
        }
        _ => None,
    };
    project::project_clone_host::PROJECT_CLONES.settle(repositories.clone());
    let pull_requests = source_control.as_ref().and_then(|services| {
        pull_request::pull_request_service::live::PullRequestLive::new(
            Arc::clone(services),
            Arc::clone(vcs.node()),
            &listen.db_path,
        )
        .map(Arc::new)
        .inspect_err(|error| eprintln!("Pull request methods stay with the Node server: {error}"))
        .ok()
    });
    review_guides::REVIEW_GUIDES.settle(make_review_guides(
        listen,
        prepared,
        pull_requests.as_ref(),
    ));
    let agent_profiles = Arc::new(
        agent_profiles::agent_profile_service::rpc::AgentProfilesHost::new(
            std::path::Path::new(&listen.state_dir),
            Some(vcs.node().clone()),
        ),
    );
    let ports = preview::port_scanner::rpc::PORT_DISCOVERY.get_or_init(|| {
        preview::port_scanner::live::port_discovery(
            vcs.node().clone(),
            prepared.background.should_run_opportunistic_work(),
        )
    });
    let of_threads = source_control.clone().zip(pull_requests.clone());
    let of_threads = of_threads.zip(listen.git_command.clone());
    orchestrator_runtime::run::set_services(of_threads.map(
        |((source_control, pull_requests), git)| orchestrator_runtime::run::ServerServices {
            vcs: Arc::clone(&vcs),
            tables: Arc::clone(&prepared.tables),
            source_control,
            pull_requests,
            git,
            agent_profiles: Arc::clone(&agent_profiles),
            ports: Arc::clone(ports),
        },
    ));
    server_get_config::set_listen(listen);
    let marketplace = Arc::new(listen.marketplace.clone());
    let marketplace_profiles = Arc::clone(&agent_profiles);
    let marketplace_manager =
        marketplace::manager::layer(marketplace::manager::MarketplaceServices {
            marketplace: Arc::clone(&marketplace),
            home_directory: listen.home_dir.clone(),
            secrets_directory: listen.secrets_dir.clone().into(),
            agent_profiles: Arc::new(move || {
                let profiles = Arc::clone(&marketplace_profiles);
                Box::pin(async move { profiles.service().await })
            }),
            fetch: marketplace::manager::connection_test::fetch(),
            node: Some(vcs.node().clone()),
        });
    inference::local_engine_manager::LOCAL_ENGINES.get_or_init(|| {
        inference::local_engine_manager::layer(
            inference::local_engine_manager::LocalEngineManagerServices {
                state_dir: listen.state_dir.clone().into(),
                home_directory: listen.home_dir.clone(),
                settings: Arc::new(
                    inference::local_engine_manager::settings::NodeLocalEngineSettings::new(
                        vcs.node().clone(),
                    ),
                ),
            },
        )
    });
    inference::inference_host::INFERENCE.get_or_init(|| {
        Arc::new(inference::inference_host::InferenceHost::production(
            vcs.node().clone(),
            prepared.background.clone(),
        ))
    });
    device::device_service::live::DEVICES.get_or_init(|| {
        Arc::new(device::device_service::live::Devices::production(
            vcs.node().clone(),
            listen.state_dir.clone().into(),
            listen.home_dir.clone(),
        ))
    });
    let device_credentials = Arc::new(device_eas_account::DeviceCredentials::new(
        std::path::Path::new(&listen.state_dir),
        listen.managed_policy,
        listen.secrets_dir.clone().into(),
    ));
    let device_test_host = Arc::new(device_test_host::DeviceTestHost::new(std::path::Path::new(
        &listen.state_dir,
    )));
    let assets = (vcs.node().answers_here() || assets::asset_host::served_here())
        .then(|| {
            let dirs = assets::asset_host::AssetDirs {
                home: listen.home_dir.clone(),
                state_dir: listen.state_dir.clone(),
                secrets_dir: listen.secrets_dir.clone(),
                mtls_dir: listen.mtls_dir.clone(),
            };
            assets::asset_host::asset_access(&dirs, db.clone())
        })
        .flatten()
        .map(Arc::new);
    let server_methods = Arc::new(server_methods::ServerMethods::new(
        server_methods::ServerMethodsInput {
            node: Arc::clone(vcs.node()),
            source_control: source_control.clone(),
            node_cwd: listen.cwd.clone(),
            refuses_updates: listen.no_self_update && !listen.managed_policy,
        },
    ));
    let without_node = vcs.node().answers_here();
    let browser = preview_browser(listen);
    if without_node {
        let state_dir = std::path::Path::new(&listen.state_dir);
        preview::own_server_browser::start(state_dir, browser.clone()).await;
    }
    let mcp_host = mcp::tool_handler::McpHost::new(vcs.node(), listen.state_dir.clone());
    let mcp = mcp::http_server::McpEndpoint::new(mcp_host.with_services(
        mcp::tool_handler::McpServices {
            tables: Some(Arc::clone(&prepared.tables)),
            store: Some(db.clone()),
            source_control: source_control.clone(),
            secrets_dir: Some(listen.secrets_dir.clone().into()),
            pull_requests: pull_requests.clone(),
            html: Some(Arc::new(html_render(listen, browser, without_node))),
        },
    ));
    Ok(Arc::new(AppState {
        mcp,
        server_methods,
        assets,
        upstream_port: prepared.internal_port,
        socket: prepared.socket,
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
        marketplace,
        marketplace_manager,
        agent_profiles,
        search_indexes: Arc::default(),
        content_indexes: Arc::default(),
        vcs,
        diff_previews: Arc::default(),
        acp_registry: Arc::new(acp_registry_catalog::AcpRegistryCatalog::new(
            std::path::Path::new(&listen.state_dir),
        )),
        lifecycle: prepared.lifecycle.clone(),
        tables: prepared.tables.clone(),
        source_control,
        pull_requests,
        source_control_rpc: repositories.as_ref().map(|state| state.rpc.clone()),
        project_clones: repositories,
        device_credentials,
        device_test_host,
        background: prepared.background.clone(),
        project_folders: Arc::default(),
        thread_search: Arc::default(),
    }))
}

async fn open_listeners(
    listen: &sidecar::Listen,
    prepared: &mut Prepared,
    state: Arc<AppState>,
) -> anyhow::Result<Vec<SocketAddr>> {
    let app: Router = Router::new().fallback(proxy::handle).with_state(state);
    let mtls = auth::mtls_server::for_listen(listen).await?;

    let mut addresses = Vec::new();
    for listener in bind(listen.host.as_deref(), listen.port).await? {
        addresses.push(listener.local_addr()?);
        let listener = Filtered {
            inner: listener,
            private_only: listen.private_network_only,
        };
        let app = app.clone();
        if let Some(mtls) = &mtls {
            let serving = auth::mtls_server::serve_public(mtls.clone(), listener, app);
            prepared.servers.spawn(serving.map_err(anyhow::Error::msg)?);
        } else {
            let app = app.into_make_service_with_connect_info::<proxy::Peer>();
            prepared
                .servers
                .spawn(axum::serve(listener, app).into_future());
        }
    }
    // Agents ask Node, as before, where this listens on no loopback address: their tokens stay on
    // this machine. A listener for private networks takes no IPv6 loopback, and one with mTLS none
    // without a client certificate.
    if let Some(address) = addresses.first()
        && !listen.private_network_only
        && mtls.is_none()
        && (address.ip().is_loopback() || address.ip().is_unspecified())
    {
        let origin = net::resolve_local_origin(listen.host.as_deref(), address.port());
        let endpoint = origin + mcp::http_server::PATH;
        mcp::http_server::LOCAL_ENDPOINT.get_or_init(|| endpoint);
    }
    Ok(addresses)
}

/// `None` leaves the guides to Node.
fn make_review_guides(
    listen: &sidecar::Listen,
    prepared: &Prepared,
    pull_requests: Option<&Arc<pull_request::pull_request_service::live::PullRequestLive>>,
) -> Option<review_guides::ReviewGuides> {
    let base_dir = std::path::Path::new(&listen.state_dir).parent()?;
    let inputs = review_guides::ReviewGuideInputs {
        live: Arc::clone(pull_requests?),
        tables: Arc::clone(&prepared.tables),
        database_path: listen.db_path.clone(),
        worktrees_dir: base_dir.join("worktrees").to_str()?.to_owned(),
        git: listen.git_command.clone()?,
    };
    Some(review_guides::ReviewGuides::new(inputs))
}

fn settings_reader(
    listen: &sidecar::Listen,
) -> source_control::server_source_control_host::ReadSettings {
    source_control::source_control_services::settings_file(
        std::path::Path::new(&listen.state_dir).join("settings.json"),
        listen.managed_policy,
    )
}

/// What the source control and issue methods read. Nothing is asked of any host here.
async fn source_control_services(
    listen: &sidecar::Listen,
    git: String,
    vcs: &vcs_branch::VcsState,
) -> anyhow::Result<source_control::source_control_services::SourceControlServices> {
    use forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
    use source_control::source_control_services as services;

    let environment = HostServices::process().environment;
    let platform = ortres_shared::host_process::platform();
    let read_settings = settings_reader(listen);
    let secrets = secrets::secret_host::SECRETS.get();
    let secrets = secrets.ok_or_else(|| anyhow::anyhow!("secrets are not served yet"))?;
    let database = rusqlite::Connection::open(&listen.db_path)?;
    database.busy_timeout(std::time::Duration::from_secs(5))?;
    ortres_db::prepare_writer(&database)?;
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let inputs = services::SourceControlInputs {
        node: Arc::clone(vcs.node()),
        read_settings,
        secrets: Arc::new(auth_server_secret_store::ServerSecretStore::open(
            &listen.secrets_dir,
        )?),
        secret_resolver: secrets.resolver(),
        vcs: Arc::new(vcs_driver_registry::layer()),
        processes: Arc::new(
            source_control::server_source_control_host::process::VcsProcess::new(
                platform,
                environment.clone(),
            ),
        ),
        git,
        limits: Arc::new(forge::source_control_core::server_source_control_rate_limit::make()),
        feature_flags: ortres_shared::feature_flags::layer(
            &ortres_shared::host_process::environment(),
        ),
        environment,
        // Node is started from ortresd's own working directory.
        working_directory: std::env::current_dir()?.to_string_lossy().into_owned(),
        projects: Arc::new(issue::issue_service::DatabaseIssueProjects {
            database_path: listen.db_path.clone(),
        }),
        bindings: Arc::new(
            issue::issue_tracker_connections::SqliteIssueTrackerBindings::new(database),
        ),
        version_base: i64::try_from(started.as_millis())?,
    };
    services::make(inputs).await.map_err(anyhow::Error::msg)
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
mod cli;
mod command_line;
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
mod projects_write_file;
#[path = "terminal/launch.rs"]
mod terminal_launch;
#[path = "terminal/native_pty.rs"]
mod terminal_native_pty;
#[path = "terminal/output_stream.rs"]
mod terminal_output_stream;
#[path = "terminal/rpc.rs"]
mod terminal_rpc;
pub(crate) use ortres_forge::server_diff_file_revisions;
pub(crate) use ortres_forge::server_issue_tracker;
pub(crate) use ortres_forge::server_pull_request_provider;
pub(crate) use ortres_forge::server_secret_resolver;
pub(crate) use ortres_forge::vcs_process;
#[path = "service_launcher/mod.rs"]
mod service_launcher;
#[path = "triage/triage_prompt.rs"]
mod triage_prompt;
#[path = "triage/triage_service.rs"]
mod triage_service;
#[path = "triage/triage_session.rs"]
mod triage_session;
mod usage;
#[path = "scheduled_tasks/webhook_filter.rs"]
mod webhook_filter;
mod without_node;
mod workspace_scan_folders;
mod zip_archive;
mod secrets {
    pub mod secret_check;
    pub mod secret_host;
    pub mod secret_provider_definitions;
    #[path = "secret_request_rpc.rs"]
    pub mod secret_request_rpc;
    pub mod secret_requests;
    pub mod secret_resolver;
}
mod text_generation {
    pub mod antigravity_text_generation;
    pub mod claude_text_generation;
    pub mod codex_text_generation;
    #[allow(clippy::module_inception)]
    pub mod text_generation;
    #[path = "text_generation_presets.rs"]
    pub mod text_generation_presets;
    #[path = "text_generator_drivers.rs"]
    pub mod text_generator_drivers;
    pub mod text_generators;
    pub mod thread_title_links;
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod runtime_tests {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::io::AsyncReadExt as _;

    /// Says nothing and ends with its input.
    fn silent_child() -> tokio::process::Child {
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("findstr.exe");
            command.arg("x");
            command
        } else {
            tokio::process::Command::new("cat")
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[test]
    fn silent_children_leave_room_for_blocking_work() {
        let runtime = super::runtime().unwrap();
        let finished = runtime.block_on(async {
            let mut children: Vec<_> = (0..12).map(|_| silent_child()).collect();
            let mut reads = tokio::task::JoinSet::new();
            for child in &mut children {
                let (mut stdout, mut stderr) =
                    (child.stdout.take().unwrap(), child.stderr.take().unwrap());
                reads.spawn(async move { stdout.read_to_end(&mut Vec::new()).await });
                reads.spawn(async move { stderr.read_to_end(&mut Vec::new()).await });
            }
            // Every read waits by now.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let work = tokio::task::spawn_blocking(|| ());
            let finished = tokio::time::timeout(Duration::from_secs(10), work).await;
            // The children end first: the runtime waits for blocking work when it is dropped.
            drop(children);
            while reads.join_next().await.is_some() {}
            finished
        });
        assert!(finished.is_ok(), "blocking work waited for the children");
    }
}
