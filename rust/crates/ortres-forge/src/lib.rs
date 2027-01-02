//! Clients of the source control hosts (GitHub, GitLab, Bitbucket, ...), of issue trackers and of
//! secret providers, with the small helpers they share with ortresd. A crate of its own, so a change
//! here or in ortresd does not compile the other one again.

// Only ortresd uses this crate, so its names keep the TypeScript spelling.
#![allow(clippy::should_implement_trait, clippy::result_unit_err)]

#[path = "auth/utils.rs"]
pub mod auth_utils;
#[path = "forge/source_control_gitlab/server_git_lab_issue_json/decode_label_events_json.rs"]
pub mod decode_label_events_json;
#[path = "forge/source_control_gitlab/server_git_lab_issue_json/decode_state_events_json.rs"]
pub mod decode_state_events_json;
pub mod forge {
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
pub mod git;
#[path = "vcs/git_checkpoints/mod.rs"]
pub mod git_checkpoints;
pub mod git_command_error;
pub mod git_execute;
pub mod git_failure_detail;
pub mod git_failure_reason;
#[path = "vcs/git_index_stat.rs"]
pub mod git_index_stat;
pub mod iso;
pub mod node_calls;
pub mod process {
    pub mod node_child_process_spawner;
}
pub mod process_runner;
pub mod scp_host;
#[path = "forge/source_control_azure_devops/server_azure_cli_launcher.rs"]
pub mod server_azure_cli_launcher;
#[path = "forge/source_control_azure_devops/server_azure_dev_ops_blob_zip.rs"]
pub mod server_azure_dev_ops_blob_zip;
#[path = "forge/source_control_azure_devops/server_azure_dev_ops_diff.rs"]
pub mod server_azure_dev_ops_diff;
#[path = "forge/source_control_core/server_diff_file_revisions.rs"]
pub mod server_diff_file_revisions;
#[path = "forge/secret_provider_core/server_driver.rs"]
pub mod server_driver;
#[path = "forge/source_control_forgejo/server_forgejo_issue_json.rs"]
pub mod server_forgejo_issue_json;
#[path = "forge/source_control_forgejo/server_forgejo_pull_request_json.rs"]
pub mod server_forgejo_pull_request_json;
#[path = "forge/source_control_forgejo/server_forgejo_pull_requests.rs"]
pub mod server_forgejo_pull_requests;
#[path = "forge/source_control_github/server_git_hub_auth_status.rs"]
pub mod server_git_hub_auth_status;
#[path = "forge/source_control_github/server_git_hub_pull_request_api/mod.rs"]
pub mod server_git_hub_pull_request_api;
#[path = "forge/source_control_github/server_git_hub_pull_request_json.rs"]
pub mod server_git_hub_pull_request_json;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/list_item_fields.rs"]
pub mod server_git_hub_pull_request_json_list_item_fields;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_check.rs"]
pub mod server_git_hub_pull_request_json_pull_request_check;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_comment.rs"]
pub mod server_git_hub_pull_request_json_pull_request_comment;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/pull_request_label.rs"]
pub mod server_git_hub_pull_request_json_pull_request_label;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/review_events.rs"]
pub mod server_git_hub_pull_request_json_review_events;
#[path = "forge/source_control_github/server_git_hub_pull_request_json/unset_timestamp.rs"]
pub mod server_git_hub_pull_request_json_unset_timestamp;
#[path = "forge/source_control_gitlab/server_git_lab_change_request_template.rs"]
pub mod server_git_lab_change_request_template;
#[path = "forge/source_control_gitlab/server_git_lab_issue_json/mod.rs"]
pub mod server_git_lab_issue_json;
#[path = "forge/source_control_gitlab/server_git_lab_merge_requests.rs"]
pub mod server_git_lab_merge_requests;
#[path = "forge/source_control_core/server_issue_tracker.rs"]
pub mod server_issue_tracker;
#[path = "forge/source_control_core/server_pull_request_checks.rs"]
pub mod server_pull_request_checks;
#[path = "forge/source_control_core/server_pull_request_provider/mod.rs"]
pub mod server_pull_request_provider;
#[path = "forge/source_control_core/server_pull_request_utils.rs"]
pub mod server_pull_request_utils;
#[path = "forge/secret_provider_core/server_secret_resolver.rs"]
pub mod server_secret_resolver;
#[path = "forge/source_control_core/server_source_control_host.rs"]
pub mod server_source_control_host;
#[path = "forge/source_control_core/server_source_control_provider.rs"]
pub mod server_source_control_provider;
#[path = "forge/source_control_tanstack_source/server_tan_stack_source_auth_status.rs"]
pub mod server_tan_stack_source_auth_status;
#[path = "secrets/settings_secret_value.rs"]
pub mod settings_secret_value;
#[path = "forge/secret_provider_core/shared_definition.rs"]
pub mod shared_definition;
pub mod source_control {
    pub mod test_host;
}
pub mod sse;
#[cfg(test)]
#[path = "../../ortres-shared/src/test_program.rs"]
mod test_program;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod test_web;
#[path = "vcs/vcs_process.rs"]
pub mod vcs_process;
pub mod yaml;
