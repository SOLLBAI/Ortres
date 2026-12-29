//! RPC methods ortresd answers itself. Everything else goes to the Node server.

use crate::agent_assets::rpc::{
    INSTALL_AGENT_SKILL, LIST_AGENT_ASSETS, REMOVE_AGENT_MCP_SERVER, REMOVE_AGENT_SKILL,
    SET_AGENT_MCP_SERVER_ENABLED, UPDATE_AGENT_SKILL,
};
use crate::cloud::relay_client_rpc;
use crate::git_prepare_pull_request_inputs::NodePullRequestInputs;
use crate::git_prepare_pull_request_thread::{
    PreparePullRequestServices, PreparePullRequestThreadInput, prepare_pull_request_thread,
};
use crate::git_resolve_pull_request::{ResolvePullRequestInput, resolve_pull_request};
use crate::git_without_node::refusals;
use crate::inference::inference_host::rpc as inference_host;
use crate::inference::latest_for_thread;
use crate::layout_command_approval_writes::{ApproveLayoutCommandsInput, approve_layout_commands};
use crate::list_entries;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::{card_methods, client_methods, import_session, project_methods};
use crate::owned_tables::{Caller, OwnedTables};
use crate::preview::port_scanner::rpc as preview_ports;
use crate::preview::sessions_rpc as preview_sessions;
use crate::project::node_projects;
use crate::provider::harness_discovery::rpc::{self as harness_discovery, DISCOVER_HARNESSES};
use crate::provider::provider_auth_rpc::read_instance;
use crate::provider::provider_installation_rpc;
use crate::provider_install;
use crate::proxy::AppState;
use crate::pull_request::pull_request_service::live::guides as review_guides;
use crate::pull_request::pull_request_service::live::{self as pull_request_live, PullRequestLive};
use crate::pull_request::pull_request_service::pull_request_rpc::STREAMS as PULL_REQUEST_STREAMS;
use crate::scheduled_tasks::host::{Hosted, SCHEDULED_TASKS};
use crate::scheduled_tasks::scheduled_task_service::rpc as scheduled;
use crate::secrets::secret_host;
use crate::server_discover_inference_servers::{self as discovery, DISCOVER_INFERENCE_SERVERS};
use crate::server_update_provider;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::source_control::source_control_rpc::{self, SourceControlRpc, SourceControlState};
use crate::source_control::source_control_services::SourceControlServices;
use crate::task_input::{Source, TaskWrite};
use crate::team_workspace_service::WorkspaceWrite;
use crate::usage::usage_limit_sources_host as usage_limits;
use crate::vcs_branch::VcsState;
use crate::workspace::client_bounds::{BRANCH_COMMITS, ClientBounds, DIFF_CONTENTS, DIFF_PREVIEW};
use crate::workspace::folder_answers;
use crate::workspace::folder_failures::{self, Listing};
use crate::workspace::task_folders::AddRepository;
use crate::workspace::task_folders::live::LiveTaskFolders;
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, stream};
use ortres_fs::metadata::{EntryMetadata, get_metadata};
use ortres_fs::read_file::{ReadFailure, ReadFile, read_file};
use ortres_protocol::{CauseReason, Exit, Failure, FromServer, RequestId, Router, Session};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
pub use ortres_store::payload_scalars::is_untrimmed;
use serde_json::{Value, json};
use std::sync::Arc;

const LIST_ENTRIES: &str = "projects.listEntries";
const SEARCH_ENTRIES: &str = "projects.searchEntries";
const SEARCH_CONTENTS: &str = "projects.searchContents";
const GET_METADATA: &str = "filesystem.getMetadata";
const READ_FILE: &str = "projects.readFile";
const GET_THREAD_INFERENCE_REQUEST: &str = "server.getThreadInferenceRequest";
const GET_THREAD_INFERENCE_STOP: &str = "server.getThreadInferenceStop";
const GET_INFERENCE_USAGE: &str = "server.getInferenceUsage";
const GET_USAGE_SUMMARY: &str = "server.getUsageSummary";
const REFRESH_USAGE_RATES: &str = "server.refreshUsageRates";
const PEER_LINK_NAMES: &str = "peerLinks.names";
const LIST_IGNORED_FILES: &str = "projects.listIgnoredFiles";
const BROWSE: &str = "filesystem.browse";
const GET_THREAD_TITLES: &str = "orchestration.getThreadTitles";
const GET_THREAD_LINK_METADATA: &str = "orchestration.getThreadLinkMetadata";
const SEARCH_THREADS: &str = "orchestration.searchThreads";
const GET_TURN_ITEM: &str = "orchestration.getTurnItem";
const GET_THREAD_PROJECTION: &str = "orchestration.getThreadProjection";
const GET_TURN_DIFF: &str = "orchestration.getTurnDiff";
const GET_FULL_THREAD_DIFF: &str = "orchestration.getFullThreadDiff";
const GET_WORKFLOW_SCRIPT: &str = "orchestration.getWorkflowScript";
const GET_THREAD_FAMILY: &str = "orchestration.getThreadFamily";
const GET_ARCHIVED_SHELL_SNAPSHOT: &str = "orchestration.getArchivedShellSnapshot";
const GET_OLDER_SETTLED_THREADS: &str = "orchestration.getOlderSettledThreads";
const GET_NATIVE_CHILD_WORK: &str = "orchestration.getNativeChildWork";
const GET_WORKTREE_THREAD_IDS: &str = "orchestration.getWorktreeThreadIds";
const LIST_REFS: &str = "vcs.listRefs";
const REVIEW_BRANCH_COMMITS: &str = "review.getBranchCommits";
const GET_DIFF_PREVIEW: &str = "review.getDiffPreview";
const GET_DIFF_FILE_CONTENTS: &str = "review.getDiffFileContents";
const ISSUES_LINKED_THREADS: &str = "issues.linkedThreads";
const PULL_REQUESTS_LINKED_THREADS: &str = "pullRequests.linkedThreads";
const TASKS_GET_DETAIL: &str = "tasks.getDetail";
const TASKS: &str = "tasks.";
const TASKS_SUBSCRIBE: &str = "tasks.subscribe";
const TASKS_CREATE: &str = "tasks.create";
const TASKS_UPDATE: &str = "tasks.update";
const TASKS_SET_STATUS: &str = "tasks.setStatus";
const TASKS_CLAIM: &str = "tasks.claim";
const TASKS_CONFIRM: &str = "tasks.confirm";
const TASKS_ASSIGN: &str = "tasks.assign";
const TASKS_ADD_UPDATE: &str = "tasks.addUpdate";
const TASKS_DELETE: &str = "tasks.delete";
const LIST_WEBHOOK_DELIVERIES: &str = "scheduledTasks.listWebhookDeliveries";
const GET_WEBHOOK_DELIVERY: &str = "scheduledTasks.getWebhookDelivery";
const SCHEDULED_TASKS_SUBSCRIBE: &str = "scheduledTasks.subscribe";
const SCHEDULED_TASKS_UPSERT: &str = "scheduledTasks.upsert";
const SCHEDULED_TASKS_SET_ENABLED: &str = "scheduledTasks.setEnabled";
const SCHEDULED_TASKS_DELETE: &str = "scheduledTasks.delete";
const SCHEDULED_TASKS_RUN_NOW: &str = "scheduledTasks.runNow";
const SCHEDULED_TASKS_ROTATE_WEBHOOK_TOKEN: &str = "scheduledTasks.rotateWebhookToken";
const TEAM_WORKSPACE_GET: &str = "teamWorkspace.get";
const TEAM_WORKSPACE: &str = "teamWorkspace.";
const TEAM_WORKSPACE_SAVE: &str = "teamWorkspace.save";
const TEAM_WORKSPACE_CLAIM_REQUEST: &str = "teamWorkspace.claimRequest";
const TEAM_WORKSPACE_RELEASE_REQUEST: &str = "teamWorkspace.releaseRequest";
const TEAM_WORKSPACE_MOVE_TEAM: &str = "teamWorkspace.moveTeam";
const WORKSPACE_TASK_FOLDER: &str = "workspace.taskFolder";
const WORKSPACE_LAYOUT_COMMANDS: &str = "workspace.layoutCommands";
const WORKSPACE_APPROVE_LAYOUT_COMMANDS: &str = "workspace.approveLayoutCommands";
const SERVER_GET_STORAGE_CLEANUP_REPORT: &str = "server.getStorageCleanupReport";
const SERVER_RUN_STORAGE_CLEANUP: &str = "server.runStorageCleanup";
const SERVER_GET_DATABASE_STORAGE: &str = "server.getDatabaseStorage";
const SERVER_RECLAIM_DATABASE_SPACE: &str = "server.reclaimDatabaseSpace";
const SERVER_PREPARE_TRIAGE: &str = "server.prepareTriage";
const WORKSPACE_LIST_FOLDERS: &str = "workspace.listFolders";
const WORKSPACE_SCAN_FOLDERS: &str = "workspace.scanFolders";
const PROJECTS_WRITE_FILE: &str = "projects.writeFile";
const SEARCH_THREAD: &str = "orchestration.searchThread";
const SEARCH_THREAD_STREAM: &str = "orchestration.searchThreadStream";
const PROJECTS_ENSURE_SCRATCH: &str = "projects.ensureScratch";
const PROJECTS_CREATE_NEW: &str = "projects.createNew";
const PROJECTS_CREATE_FROM_THREAD: &str = "projects.createFromThread";
const GUEST_SHARE_CREATE: &str = "guestShare.create";
const SEARCH_ACP_REGISTRY: &str = "server.searchAcpRegistry";
const PREPARE_ACP_AGENT: &str = "server.prepareAcpRegistryAgent";
const REPORT_CLIENT_ACTIVITY: &str = "server.reportClientActivity";
const UNINSTALL_ACP_BINARY: &str = "server.uninstallAcpRegistryManagedBinary";
const MARKETPLACE_LIST: &str = "marketplace.list";
const AGENT_PROFILES_SUBSCRIBE: &str =
    crate::agent_profiles::agent_profile_service::rpc::AGENT_PROFILES_SUBSCRIBE;
const GIT_RUN_STACKED_ACTION: &str = crate::git_run_stacked_action::GIT_RUN_STACKED_ACTION;
const MARKETPLACE_SUBSCRIBE: &str = crate::marketplace::manager::rpc::MARKETPLACE_SUBSCRIBE;
const PROVIDER_CHATGPT_HANDOFF_SUBSCRIBE: &str = "provider.chatgpt.handoff.subscribe";
use crate::project::agent_session_routes::{
    self as agent_sessions, IMPORT as AGENT_SESSIONS_IMPORT, SCAN as AGENT_SESSIONS_SCAN,
};
use crate::provider_chatgpt_reconnect_profile::PROVIDER_CHATGPT_RECONNECT_PROFILE;
const ATTACHMENTS_CREATE_UPLOAD_URL: &str = "attachments.createUploadUrl";
const ATTACHMENTS_DELETE: &str = "attachments.delete";
const ASSETS_CREATE_URL: &str = "assets.createUrl";
const ASSETS_PERSIST_CHAT_ATTACHMENTS: &str = "assets.persistChatAttachments";
use crate::server_list_text_generator_models::LIST_TEXT_GENERATOR_MODELS;
use crate::server_settings::GET_SETTINGS;
use crate::server_update_settings::UPDATE_SETTINGS;
const SERVER_PROBE: &str = "server.probe";
const SUBSCRIBE_VCS_BRANCH: &str = "subscribeVcsBranch";
const SUBSCRIBE_VCS_STATUS: &str = "subscribeVcsStatus";
const SUBSCRIBE_SERVER_LIFECYCLE: &str = "subscribeServerLifecycle";
const VCS_REFRESH_STATUS: &str = "vcs.refreshStatus";
const VCS_CREATE_REF: &str = "vcs.createRef";
const VCS_INIT: &str = "vcs.init";
const VCS_CREATE_WORKTREE: &str = "vcs.createWorktree";
const VCS_REMOVE_WORKTREE: &str = "vcs.removeWorktree";
const VCS_PULL: &str = "vcs.pull";
const GIT_RESOLVE_PULL_REQUEST: &str = "git.resolvePullRequest";
const GIT_PREPARE_PULL_REQUEST_THREAD: &str = "git.preparePullRequestThread";
const WORKSPACE_ADD_TASK_FOLDER_REPOSITORY: &str = "workspace.addTaskFolderRepository";
const VCS_SWITCH_REF: &str = "vcs.switchRef";
/// `GIT_LIST_BRANCHES_MAX_LIMIT` in packages/contracts/src/git.ts.
const LIST_REFS_MAX_LIMIT: u64 = 200;
/// More ids than this go to Node rather than near SQLite's bound-parameter limit.
const THREAD_IDS_LIMIT: usize = 1000;
/// `ProjectListIgnoredFilesInput.query` in packages/contracts/src/project.ts.
const IGNORED_QUERY_MAX_LENGTH: usize = 256;
/// The defect a local method fails with to hand its request back to Node.
const DEFER_TAG: &str = "OrtresdDefer";
/// `FILESYSTEM_PATH_MAX_LENGTH` and `FILESYSTEM_METADATA_BATCH_LIMIT` in packages/contracts/src/filesystem.ts.
const PATH_MAX_LENGTH: usize = 512;
const METADATA_BATCH_LIMIT: usize = 64;

/// `WorkspaceAddTaskFolderRepositoryInput` with texts its decode keeps as they are.
fn is_local_add_task_folder_repository(payload: &Value) -> bool {
    AddRepository::read(payload).is_some_and(|input| {
        payload["threadId"].as_str() == Some(&input.thread_id)
            && payload["repositoryPath"].as_str() == Some(&input.repository_path)
    })
}

/// Whether this client message is handled here. A request is taken only when
/// its payload is one Rust answers exactly like Node; anything unusual,
/// invalid payloads included, goes to Node for Node's own answer.
pub fn is_local(message: &Value, session: &Session) -> bool {
    match message.get("_tag").and_then(Value::as_str) {
        Some("Request") => {
            let payload = message.get("payload");
            message.get("isNotification") != Some(&Value::Bool(true))
                && match message.get("tag").and_then(Value::as_str) {
                    Some(LIST_ENTRIES) => payload.is_some_and(|payload| {
                        is_ported_list_entries(payload)
                            || crate::file_search::is_valid_list_input(payload)
                    }),
                    Some(SEARCH_ENTRIES) => payload.is_some_and(crate::file_search::is_valid_input),
                    Some(SEARCH_CONTENTS) => {
                        payload.is_some_and(crate::file_search::contents::is_valid_input)
                    }
                    Some(GET_DIFF_PREVIEW) => {
                        payload.is_some_and(crate::vcs_status::review_diff_preview::is_valid_input)
                    }
                    Some(SEARCH_ACP_REGISTRY) => {
                        payload.is_some_and(crate::acp_registry_catalog::is_valid_search)
                    }
                    Some(PREPARE_ACP_AGENT) => {
                        payload.is_some_and(crate::acp_registry_catalog::is_valid_prepare)
                    }
                    Some(tag) if crate::acp_registry_management::handles(tag) => payload
                        .is_some_and(|payload| {
                            crate::acp_registry_management::is_valid_input(tag, payload)
                        }),
                    Some(tag) if crate::workflows_rpc::handles(tag) => {
                        payload.is_some_and(|payload| crate::workflows_rpc::is_local(tag, payload))
                    }
                    Some(tag) if crate::provider_sign_in::handles(tag) => {
                        payload.is_some_and(|payload| {
                            crate::provider_sign_in::is_valid_input(tag, payload)
                        })
                    }
                    Some(REPORT_CLIENT_ACTIVITY) => payload.is_some(),
                    Some(
                        provider_install::START
                        | provider_install::SUBSCRIBE
                        | provider_install::REMOVE,
                    ) => payload.and_then(read_instance).is_some(),
                    Some(provider_install::CANCEL) => payload
                        .and_then(provider_installation_rpc::read_cancel)
                        .is_some(),
                    Some(PROVIDER_CHATGPT_RECONNECT_PROFILE) => payload
                        .is_some_and(crate::provider_chatgpt_reconnect_profile::is_valid_input),
                    Some(relay_client_rpc::STATUS | relay_client_rpc::INSTALL) => {
                        payload.is_some_and(relay_client_rpc::is_valid_input)
                    }
                    Some(LIST_TEXT_GENERATOR_MODELS) => payload
                        .is_some_and(crate::server_list_text_generator_models::is_valid_input),
                    Some(UNINSTALL_ACP_BINARY) => {
                        payload.is_some_and(crate::acp_registry_catalog::is_valid_uninstall)
                    }
                    Some(DISCOVER_HARNESSES) => {
                        payload.is_some_and(harness_discovery::is_valid_input)
                    }
                    Some(DISCOVER_INFERENCE_SERVERS) => {
                        payload.is_some_and(discovery::is_valid_input)
                    }
                    Some(
                        tag @ (LIST_AGENT_ASSETS
                        | INSTALL_AGENT_SKILL
                        | REMOVE_AGENT_SKILL
                        | UPDATE_AGENT_SKILL
                        | REMOVE_AGENT_MCP_SERVER
                        | SET_AGENT_MCP_SERVER_ENABLED),
                    ) => payload.is_some_and(|payload| {
                        crate::agent_assets::rpc::is_valid_input(tag, payload)
                    }),
                    Some(tag) if crate::server_keybindings::handles(tag) => {
                        payload.is_some_and(|payload| {
                            crate::server_keybindings::is_valid_input(tag, payload)
                        })
                    }
                    Some(GET_METADATA) => payload.is_some_and(is_valid_get_metadata),
                    Some(READ_FILE) => payload.is_some_and(is_valid_read_file),
                    Some(LIST_IGNORED_FILES) => payload.is_some_and(is_valid_list_ignored_files),
                    Some(BROWSE) => payload.is_some_and(is_valid_browse),
                    Some(LIST_REFS) => payload.is_some_and(is_valid_list_refs),
                    Some(REVIEW_BRANCH_COMMITS) => payload.is_some_and(is_valid_branch_commits),
                    Some(GET_DIFF_FILE_CONTENTS) => {
                        payload.is_some_and(is_valid_diff_file_contents)
                    }
                    Some(PEER_LINK_NAMES | GET_SETTINGS) => payload.is_some_and(Value::is_object),
                    Some(tag @ (AGENT_SESSIONS_SCAN | AGENT_SESSIONS_IMPORT)) => {
                        payload.is_some_and(|payload| agent_sessions::is_valid_input(tag, payload))
                    }
                    Some(UPDATE_SETTINGS) => {
                        payload.is_some_and(crate::server_update_settings::is_valid_input)
                    }
                    Some(tag) if crate::peer::rpc::handles(tag) => payload
                        .is_some_and(|payload| crate::peer::rpc::is_valid_input(tag, payload)),
                    Some(SERVER_PROBE) => payload.is_some_and(crate::server_probe::is_valid_input),
                    Some(crate::server_get_config::SERVER_GET_CONFIG) => {
                        payload.is_some_and(Value::is_object)
                    }
                    Some(crate::server_refresh_providers::REFRESH_PROVIDERS) => {
                        payload.is_some_and(crate::server_refresh_providers::is_valid_input)
                    }
                    Some(crate::subscribe_server_config::SUBSCRIBE_SERVER_CONFIG) => payload
                        .is_some_and(|payload| {
                            crate::subscribe_server_config::Options::read(payload).is_some()
                        }),
                    Some(SUBSCRIBE_SERVER_LIFECYCLE) => payload.is_some_and(Value::is_object),
                    Some(crate::auth::access_stream::SUBSCRIBE_AUTH_ACCESS) => {
                        payload.is_some_and(Value::is_object)
                    }
                    Some(GET_WORKFLOW_SCRIPT) => payload.is_some_and(is_valid_workflow_script),
                    Some(GET_THREAD_TITLES | GET_THREAD_LINK_METADATA) => {
                        payload.is_some_and(is_valid_thread_ids)
                    }
                    Some(GET_TURN_ITEM) => payload.is_some_and(is_valid_get_turn_item),
                    Some(GET_THREAD_PROJECTION) => {
                        payload.is_some_and(crate::thread_projection_rpcs::is_valid_input)
                    }
                    Some(GET_THREAD_FAMILY) => payload.is_some_and(|payload| {
                        payload
                            .get("threadId")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
                    }),
                    Some(GET_ARCHIVED_SHELL_SNAPSHOT) => payload.is_some_and(Value::is_object),
                    Some(GET_OLDER_SETTLED_THREADS) => payload.is_some_and(|payload| {
                        crate::older_settled::parse_input(payload).is_some()
                    }),
                    Some(GET_NATIVE_CHILD_WORK) => payload.is_some_and(|payload| {
                        crate::orchestration_get_native_child_work::is_valid_input(payload)
                    }),
                    Some(GET_WORKTREE_THREAD_IDS) => payload.is_some_and(|payload| {
                        crate::orchestration_get_worktree_thread_ids::is_valid_input(payload)
                    }),
                    Some(SEARCH_THREAD | SEARCH_THREAD_STREAM) => payload.is_some_and(|payload| {
                        crate::orchestration_thread_search::read_search_thread(payload).is_some()
                    }),
                    Some(PROJECTS_ENSURE_SCRATCH) => payload.is_some_and(Value::is_object),
                    Some(PROJECTS_CREATE_NEW) => payload.is_some_and(|payload| {
                        crate::project::managed_project_folders::rpc::read_name(payload).is_some()
                    }),
                    Some(PROJECTS_CREATE_FROM_THREAD) => payload.is_some_and(|payload| {
                        crate::project::scratch_thread_promotion_rpc::read_create_from_thread(
                            payload,
                        )
                        .is_some()
                    }),
                    Some(GUEST_SHARE_CREATE) => payload.is_some_and(|payload| {
                        crate::guest_share_rpc::read_create(payload).is_some()
                    }),
                    Some(SEARCH_THREADS) => payload.is_some_and(|payload| {
                        crate::thread_search_rpcs::parse_search_threads(payload).is_some()
                    }),
                    Some(GET_TURN_DIFF) => {
                        payload.is_some_and(crate::turn_diff::is_valid_turn_diff_input)
                    }
                    Some(GET_FULL_THREAD_DIFF) => {
                        payload.is_some_and(crate::turn_diff::is_valid_full_thread_diff_input)
                    }
                    Some(SUBSCRIBE_VCS_BRANCH) => payload.is_some_and(is_valid_vcs_status_input),
                    Some(SUBSCRIBE_VCS_STATUS) => payload.is_some_and(|payload| {
                        is_valid_vcs_status_input(payload)
                            && is_optional_bool(payload, "includeRemote")
                    }),
                    Some(VCS_REFRESH_STATUS) => payload.is_some_and(|payload| {
                        is_valid_vcs_status_input(payload) && is_optional_bool(payload, "localOnly")
                    }),
                    Some(VCS_CREATE_REF) => {
                        payload.is_some_and(crate::vcs_write::is_local_create_ref)
                    }
                    Some(VCS_INIT) => payload.is_some_and(crate::vcs_write::is_local_init),
                    Some(VCS_CREATE_WORKTREE) => {
                        payload.is_some_and(crate::vcs_write::is_local_create_worktree)
                    }
                    Some(VCS_REMOVE_WORKTREE) => {
                        payload.is_some_and(crate::vcs_write::is_local_remove_worktree)
                    }
                    Some(VCS_PULL) => payload.is_some_and(crate::vcs_write::is_local_pull),
                    Some(WORKSPACE_ADD_TASK_FOLDER_REPOSITORY) => {
                        payload.is_some_and(is_local_add_task_folder_repository)
                    }
                    Some(SERVER_GET_STORAGE_CLEANUP_REPORT) => payload
                        .is_some_and(crate::server_get_storage_cleanup_report::is_valid_input),
                    Some(SERVER_RUN_STORAGE_CLEANUP) => {
                        payload.is_some_and(crate::server_run_storage_cleanup::is_valid_input)
                    }
                    Some(SERVER_GET_DATABASE_STORAGE | SERVER_RECLAIM_DATABASE_SPACE) => {
                        payload.is_some_and(Value::is_object)
                    }
                    Some(SERVER_PREPARE_TRIAGE) => {
                        payload.is_some_and(crate::server_prepare_triage::is_valid_input)
                    }
                    Some(VCS_SWITCH_REF) => {
                        payload.is_some_and(crate::vcs_write::is_local_switch_ref)
                    }
                    Some(GIT_PREPARE_PULL_REQUEST_THREAD) => payload.is_some_and(|payload| {
                        PreparePullRequestThreadInput::read(payload).is_some()
                    }),
                    Some(GIT_RUN_STACKED_ACTION) => {
                        payload.is_some_and(crate::git_run_stacked_action::is_valid_input)
                    }
                    Some(GIT_RESOLVE_PULL_REQUEST) => payload
                        .is_some_and(|payload| ResolvePullRequestInput::read(payload).is_some()),
                    Some(ISSUES_LINKED_THREADS) => {
                        payload.is_some_and(crate::linked_threads::is_valid_input)
                    }
                    Some(PULL_REQUESTS_LINKED_THREADS) => {
                        payload.is_some_and(crate::pr_linked_threads::is_valid_input)
                    }
                    Some(TASKS_GET_DETAIL) => payload.is_some_and(is_valid_task_detail),
                    Some(TASKS_SUBSCRIBE) => payload
                        .is_some_and(|payload| crate::task_input::list_input(payload).is_some()),
                    Some(
                        tag @ (TASKS_CREATE | TASKS_UPDATE | TASKS_SET_STATUS | TASKS_CLAIM
                        | TASKS_CONFIRM | TASKS_ASSIGN | TASKS_ADD_UPDATE | TASKS_DELETE),
                    ) => payload.is_some_and(|payload| task_write(tag, payload).is_some()),
                    Some(
                        tag @ (TEAM_WORKSPACE_SAVE
                        | TEAM_WORKSPACE_CLAIM_REQUEST
                        | TEAM_WORKSPACE_RELEASE_REQUEST
                        | TEAM_WORKSPACE_MOVE_TEAM),
                    ) => payload.is_some_and(|payload| workspace_write(tag, payload).is_some()),
                    Some(LIST_WEBHOOK_DELIVERIES) => {
                        payload.is_some_and(crate::webhook_deliveries::is_valid_list)
                    }
                    Some(GET_WEBHOOK_DELIVERY) => {
                        payload.is_some_and(crate::webhook_deliveries::is_valid_get)
                    }
                    Some(SCHEDULED_TASKS_SUBSCRIBE) => payload.is_some_and(Value::is_object),
                    Some(SCHEDULED_TASKS_UPSERT) => {
                        payload.is_some_and(|payload| scheduled::read_upsert(payload).is_some())
                    }
                    Some(SCHEDULED_TASKS_SET_ENABLED) => payload
                        .is_some_and(|payload| scheduled::read_set_enabled(payload).is_some()),
                    Some(
                        SCHEDULED_TASKS_DELETE
                        | SCHEDULED_TASKS_RUN_NOW
                        | SCHEDULED_TASKS_ROTATE_WEBHOOK_TOKEN,
                    ) => payload.is_some_and(|payload| scheduled::read_id(payload).is_some()),
                    Some(TEAM_WORKSPACE_GET) => {
                        payload.is_some_and(crate::team_workspace::is_valid_input)
                    }
                    Some(WORKSPACE_TASK_FOLDER) => payload.is_some_and(|payload| {
                        crate::task_folder::is_valid_input(payload, "worktreePath")
                    }),
                    Some(WORKSPACE_LAYOUT_COMMANDS | WORKSPACE_LIST_FOLDERS) => payload
                        .is_some_and(|payload| {
                            crate::task_folder::is_valid_input(payload, "projectId")
                        }),
                    Some(WORKSPACE_APPROVE_LAYOUT_COMMANDS) => payload
                        .is_some_and(|payload| ApproveLayoutCommandsInput::read(payload).is_some()),
                    Some(WORKSPACE_SCAN_FOLDERS) => {
                        payload.is_some_and(crate::workspace_scan_folders::is_valid_input)
                    }
                    Some(PROJECTS_WRITE_FILE) => {
                        payload.is_some_and(crate::projects_write_file::is_valid_input)
                    }
                    Some(MARKETPLACE_LIST) => {
                        payload.is_some_and(crate::marketplace::is_valid_input)
                    }
                    Some(
                        tag @ (MARKETPLACE_SUBSCRIBE
                        | "marketplace.install"
                        | "marketplace.configure"
                        | "marketplace.assign"
                        | "marketplace.setEnabled"
                        | "marketplace.setTool"
                        | "marketplace.test"
                        | "marketplace.update"
                        | "marketplace.uninstall"),
                    ) => payload.is_some_and(|payload| {
                        crate::marketplace::manager::rpc::is_valid_input(tag, payload)
                    }),
                    Some(
                        tag @ ("localEngines.list"
                        | "localEngines.control"
                        | "localEngines.update"
                        | "localEngines.manageModel"
                        | "localEngines.saveConfig"
                        | "localEngines.getLogs"),
                    ) => payload.is_some_and(|payload| {
                        crate::inference::local_engine_manager::rpc::is_valid_input(tag, payload)
                    }),
                    Some(tag @ (inference_host::REFRESH | inference_host::CHECK_IMAGES)) => {
                        payload.is_some_and(|payload| inference_host::is_valid_input(tag, payload))
                    }
                    Some(secret_host::CHECK) => payload.is_some_and(secret_host::is_valid_check),
                    Some(server_update_provider::METHOD) => {
                        payload.is_some_and(server_update_provider::is_valid_input)
                    }
                    Some(usage_limits::CONSUME_RESET_CREDIT) => payload.is_some_and(|payload| {
                        usage_limits::is_valid_consume(payload)
                            || (payload.get("sourceId").is_none()
                                && crate::provider_reset_credit::is_valid_input(payload))
                    }),
                    Some(tag) if preview_sessions::handles(tag) => payload
                        .is_some_and(|payload| preview_sessions::is_valid_input(tag, payload)),
                    Some(preview_ports::STOP_LOCAL_SERVER) => {
                        payload.is_some_and(preview_ports::is_valid_stop)
                    }
                    Some(preview_ports::SUBSCRIBE_LOCAL_SERVERS) => {
                        payload.is_some_and(preview_ports::is_valid_subscribe)
                    }
                    Some(tag)
                        if crate::resource_monitor::resource_monitor::methods::handles(tag) =>
                    {
                        payload.is_some_and(|payload| {
                            crate::resource_monitor::resource_monitor::methods::is_local(
                                tag, payload,
                            )
                        })
                    }
                    Some(tag) if crate::server_methods::handles(tag) => {
                        payload.is_some_and(|payload| crate::server_methods::is_local(tag, payload))
                    }
                    Some(
                        tag @ (AGENT_PROFILES_SUBSCRIBE
                        | "agentProfiles.create"
                        | "agentProfiles.update"
                        | "agentProfiles.setArchived"
                        | "agentProfiles.delete"),
                    ) => payload.is_some_and(|payload| {
                        crate::agent_profiles::agent_profile_service::rpc::is_valid_input(
                            tag, payload,
                        )
                    }),
                    Some(ASSETS_CREATE_URL) => {
                        session.handles(ASSETS_CREATE_URL)
                            && payload.is_some_and(|payload| {
                                crate::assets::asset_url_rpc::read_create_url(payload).is_some()
                            })
                    }
                    Some(ATTACHMENTS_CREATE_UPLOAD_URL) => {
                        payload.is_some_and(crate::attachments_create_upload_url::is_valid_input)
                    }
                    Some(ASSETS_PERSIST_CHAT_ATTACHMENTS) => {
                        payload.is_some_and(crate::assets_persist_chat_attachments::is_valid_input)
                    }
                    Some(ATTACHMENTS_DELETE) => {
                        payload.is_some_and(crate::attachments_delete::is_valid_input)
                    }
                    Some(GET_INFERENCE_USAGE) => payload.is_some_and(|payload| {
                        matches!(
                            payload.get("window").and_then(Value::as_str),
                            Some("24h" | "7d")
                        )
                    }),
                    Some(GET_USAGE_SUMMARY) => {
                        payload.is_some_and(crate::usage_summary::is_valid_input)
                    }
                    Some(REFRESH_USAGE_RATES) => {
                        payload.is_some_and(crate::server_refresh_usage_rates::is_valid_input)
                    }
                    Some(GET_THREAD_INFERENCE_REQUEST) => payload.is_some_and(|payload| {
                        payload
                            .get("threadId")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
                    }),
                    Some(GET_THREAD_INFERENCE_STOP) => {
                        payload.is_some_and(crate::server_get_thread_inference_stop::is_valid_input)
                    }
                    Some(tag)
                        if is_issue_method(tag)
                            || is_repository_method(tag)
                            || is_pull_request_method(tag) =>
                    {
                        payload.is_some_and(Value::is_object)
                    }
                    Some(tag) if review_guides::handles(tag) => {
                        payload.is_some_and(|payload| review_guides::is_valid_input(tag, payload))
                    }
                    Some(tag) if is_project_clone_method(tag) => {
                        session.handles(tag)
                            && payload.is_some_and(|payload| {
                                crate::project::project_clone_rpc::is_valid_input(tag, payload)
                            })
                    }
                    Some(tag) if client_methods::is_client_method(tag) => {
                        payload.is_some_and(|payload| client_methods::is_here(tag, payload))
                    }
                    Some(import_session::IMPORT) => payload.is_some_and(import_session::is_here),
                    Some(project_methods::MUTATE) => payload.is_some_and(project_methods::is_here),
                    Some(tag) if card_methods::handles(tag) => {
                        payload.is_some_and(|payload| card_methods::is_here(tag, payload))
                    }
                    Some(tag) if crate::terminal_rpc::is_client_method(tag) => {
                        crate::terminal_rpc::TERMINALS.are_here()
                            && payload.is_some_and(|payload| {
                                crate::terminal_rpc::is_valid_input(tag, payload)
                            })
                    }
                    Some(crate::shell_open_in_editor::SHELL_OPEN_IN_EDITOR) => {
                        payload.is_some_and(crate::shell_open_in_editor::is_valid_input)
                    }
                    Some(crate::device_eas_account::DEVICE_EAS_ACCOUNT) => {
                        payload.is_some_and(crate::device_eas_account::is_valid_input)
                    }
                    Some(crate::device_simlock_identity::DEVICE_SIMLOCK_IDENTITY) => {
                        payload.is_some_and(crate::device_simlock_identity::is_valid_input)
                    }
                    Some(crate::device_test_host::DEVICE_TEST_HOST) => {
                        payload.is_some_and(crate::device_test_host::is_valid_input)
                    }
                    Some(PROVIDER_CHATGPT_HANDOFF_SUBSCRIBE) => payload
                        .is_some_and(crate::provider_chatgpt_handoff_subscribe::is_valid_input),
                    Some(tag) if is_device_service_method(tag) => payload.is_some_and(|payload| {
                        crate::device::device_service::rpc::is_valid_input(tag, payload)
                    }),
                    _ => false,
                }
        }
        Some("Ack" | "Interrupt") => message
            .get("requestId")
            .and_then(RequestId::from_value)
            .is_some_and(|id| session.owns(&id)),
        _ => false,
    }
}

fn task_write(tag: &str, payload: &Value) -> Option<TaskWrite> {
    TaskWrite::read(tag.strip_prefix(TASKS)?, payload, Source::Client)
}

fn workspace_write(tag: &str, payload: &Value) -> Option<WorkspaceWrite> {
    WorkspaceWrite::read(tag.strip_prefix(TEAM_WORKSPACE)?, payload, Source::Client)
}

/// The file-tree form (`directoryPath` given). Without it the listing comes from
/// the search index (`file_search::list`).
fn is_ported_list_entries(payload: &Value) -> bool {
    let trimmed = |key: &str, allow_empty: bool| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| is_untrimmed(text) && (allow_empty || !text.is_empty()))
    };
    trimmed("cwd", false) && trimmed("directoryPath", true)
}

/// `FilesystemGetMetadataInput`; anything it would reject or rewrite goes to Node.
fn is_valid_get_metadata(payload: &Value) -> bool {
    payload
        .get("paths")
        .and_then(Value::as_array)
        .is_some_and(|paths| {
            (1..=METADATA_BATCH_LIMIT).contains(&paths.len())
                && paths.iter().all(|path| {
                    path.as_str().is_some_and(|text| {
                        !text.is_empty()
                            && is_untrimmed(text)
                            // JavaScript counts string length in UTF-16 units.
                            && text.encode_utf16().count() <= PATH_MAX_LENGTH
                    })
                })
        })
}

/// `VcsStatusInput`; anything it would reject or rewrite goes to Node.
pub fn is_valid_vcs_status_input(payload: &Value) -> bool {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd))
}

/// `Schema.optional(Schema.Boolean)`: absent, or a boolean.
fn is_optional_bool(payload: &Value, key: &str) -> bool {
    payload.get(key).is_none_or(Value::is_boolean)
}

/// `VcsListRefsInput`; anything it would reject or rewrite goes to Node.
fn is_valid_list_refs(payload: &Value) -> bool {
    let text = |key: &str, max: usize| {
        payload.get(key).is_none_or(|value| {
            value.as_str().is_some_and(|text| {
                !text.is_empty() && is_untrimmed(text) && text.encode_utf16().count() <= max
            })
        })
    };
    let max_safe = (1u64 << 53) - 1;
    payload.get("cwd").is_some()
        && text("cwd", usize::MAX)
        && text("query", IGNORED_QUERY_MAX_LENGTH)
        && payload
            .get("cursor")
            .is_none_or(|n| n.as_u64().is_some_and(|n| n <= max_safe))
        && payload.get("limit").is_none_or(|n| {
            n.as_u64()
                .is_some_and(|n| (1..=LIST_REFS_MAX_LIMIT).contains(&n))
        })
        && ["includeMatchingRemoteRefs", "refresh"]
            .iter()
            .all(|key| payload.get(*key).is_none_or(Value::is_boolean))
        && payload.get("refKind").is_none_or(|kind| {
            kind.as_str()
                .is_some_and(|kind| matches!(kind, "all" | "local" | "remote"))
        })
}

/// `ReviewBranchCommitsInput`; anything it would reject or rewrite goes to Node.
/// `GitRefName` trims only ASCII whitespace, so other edge whitespace is kept.
fn is_valid_branch_commits(payload: &Value) -> bool {
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd));
    let base_ref = payload.get("baseRef").is_none_or(|base_ref| {
        base_ref.as_str().is_some_and(|base_ref| {
            !base_ref.is_empty() && crate::list_refs::trim_ascii(base_ref) == base_ref
        })
    });
    cwd && base_ref
}

/// `ReviewDiffFileContentsInput`; anything it would reject or rewrite goes to Node.
fn is_valid_diff_file_contents(payload: &Value) -> bool {
    let text = |value: &Value, trimmed: bool| {
        value
            .as_str()
            .is_some_and(|text| !text.is_empty() && (!trimmed || is_untrimmed(text)))
    };
    let git_ref = |key: &str| {
        payload
            .get(key)
            .is_some_and(|value| value.is_null() || text(value, true))
    };
    let one_of = |key: &str, allowed: &[&str]| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| allowed.contains(&value))
    };
    payload.get("cwd").is_some_and(|cwd| text(cwd, true))
        && one_of("sourceKind", &["working-tree", "branch-range", "commit"])
        && one_of(
            "changeType",
            &["change", "rename-pure", "rename-changed", "new", "deleted"],
        )
        && git_ref("baseRef")
        && git_ref("headRef")
        && payload.get("oldPath").is_some_and(|path| text(path, false))
        && payload.get("newPath").is_some_and(|path| text(path, false))
}

fn is_valid_list_ignored_files(payload: &Value) -> bool {
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd));
    let query = payload.get("query").is_none_or(|query| {
        query.as_str().is_some_and(|query| {
            is_untrimmed(query) && query.encode_utf16().count() <= IGNORED_QUERY_MAX_LENGTH
        })
    });
    cwd && query
}

/// `OrchestrationV2GetThreadTitlesInput`: `threadIds`, each a `ThreadId`.
fn is_valid_thread_ids(payload: &Value) -> bool {
    payload
        .get("threadIds")
        .and_then(Value::as_array)
        .is_some_and(|ids| {
            ids.len() <= THREAD_IDS_LIMIT
                && ids.iter().all(|id| {
                    id.as_str()
                        .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
                })
        })
}

/// `OrchestrationV2GetTurnItemInput`; anything it would reject or rewrite goes to Node.
fn is_valid_get_turn_item(payload: &Value) -> bool {
    let id = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
    };
    id("threadId") && id("itemId") && payload.get("revision").is_none_or(Value::is_string)
}

/// `TaskDetailInput`: one `TaskId`.
fn is_valid_task_detail(payload: &Value) -> bool {
    payload
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
}

/// `OrchestrationV2GetWorkflowScriptInput`: a `ThreadId` and a trimmed `scriptPath`.
fn is_valid_workflow_script(payload: &Value) -> bool {
    let trimmed = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
    };
    trimmed("threadId") && trimmed("scriptPath")
}

/// `FilesystemBrowseInput`; anything it would reject or rewrite goes to Node.
fn is_valid_browse(payload: &Value) -> bool {
    let path = |value: &Value| {
        value.as_str().is_some_and(|text| {
            !text.is_empty() && is_untrimmed(text) && text.encode_utf16().count() <= PATH_MAX_LENGTH
        })
    };
    payload.get("partialPath").is_some_and(path) && payload.get("cwd").is_none_or(path)
}

/// `ProjectReadFileInput`; anything it would reject or rewrite goes to Node.
fn is_valid_read_file(payload: &Value) -> bool {
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd));
    let relative_path = payload
        .get("relativePath")
        .and_then(Value::as_str)
        .is_some_and(|path| !path.is_empty() && path.encode_utf16().count() <= PATH_MAX_LENGTH);
    let allow_missing = payload.get("allowMissing").is_none_or(Value::is_boolean);
    cwd && relative_path && allow_missing
}

fn read_file_json(answer: ReadFile) -> Result<Value, ReadFailure> {
    match answer {
        ReadFile::Read {
            relative_path,
            contents,
            byte_length,
            truncated,
        } => Ok(json!({
            "relativePath": relative_path,
            "contents": contents,
            "byteLength": byte_length,
            "truncated": truncated,
        })),
        ReadFile::Absent { relative_path } => Ok(json!({
            "relativePath": relative_path,
            "contents": "",
            "byteLength": 0,
            "truncated": false,
            "exists": false,
        })),
        ReadFile::Defer(failure) => Err(failure),
    }
}

/// Methods of the device service, which ortresd alone runs.
fn is_device_service_method(tag: &str) -> bool {
    use crate::device::device_service::rpc::{SUBSCRIBE_DEVICE_STATE, UNARY};
    tag == SUBSCRIBE_DEVICE_STATE || UNARY.iter().any(|(method, _)| *method == tag)
}

/// Methods whose handler may hand its request back to Node.
pub fn may_hand_back(tag: &str) -> bool {
    if tag == crate::auth::access_stream::SUBSCRIBE_AUTH_ACCESS
        || tag == crate::server_get_config::SERVER_GET_CONFIG
        || tag == crate::server_refresh_providers::REFRESH_PROVIDERS
        || tag == crate::subscribe_server_config::SUBSCRIBE_SERVER_CONFIG
        || crate::resource_monitor::resource_monitor::methods::handles(tag)
        || crate::acp_registry_management::handles(tag)
        || crate::provider_sign_in::handles(tag)
        || crate::server_methods::handles(tag)
        || card_methods::may_hand_back(tag)
        || crate::workflows_rpc::handles(tag)
    {
        return true;
    }
    if crate::marketplace::manager::rpc::UNARY.contains(&tag)
        || crate::agent_profiles::agent_profile_service::rpc::UNARY.contains(&tag)
    {
        return true;
    }
    if is_issue_method(tag)
        || is_repository_method(tag)
        || is_pull_request_method(tag)
        || review_guides::handles(tag)
        || is_project_clone_method(tag)
        || is_device_service_method(tag)
        || crate::server_keybindings::handles(tag)
        || crate::peer::rpc::handles(tag)
        || preview_sessions::handles(tag)
    {
        return true;
    }
    matches!(
        tag,
        relay_client_rpc::STATUS
            | relay_client_rpc::INSTALL
            | secret_host::CHECK
            | import_session::IMPORT
            | usage_limits::CONSUME_RESET_CREDIT
            | server_update_provider::METHOD
            | READ_FILE
            | LIST_ENTRIES
            | crate::device_eas_account::DEVICE_EAS_ACCOUNT
            | crate::device_simlock_identity::DEVICE_SIMLOCK_IDENTITY
            | crate::device_test_host::DEVICE_TEST_HOST
            | SEARCH_ENTRIES
            | SEARCH_CONTENTS
            | GET_DIFF_PREVIEW
            | SEARCH_ACP_REGISTRY
            | PREPARE_ACP_AGENT
            | provider_install::START
            | provider_install::CANCEL
            | provider_install::SUBSCRIBE
            | provider_install::REMOVE
            | preview_ports::STOP_LOCAL_SERVER
            | preview_ports::SUBSCRIBE_LOCAL_SERVERS
            | UNINSTALL_ACP_BINARY
            | DISCOVER_HARNESSES
            | DISCOVER_INFERENCE_SERVERS
            | REPORT_CLIENT_ACTIVITY
            | LIST_AGENT_ASSETS
            | INSTALL_AGENT_SKILL
            | REMOVE_AGENT_SKILL
            | UPDATE_AGENT_SKILL
            | REMOVE_AGENT_MCP_SERVER
            | SET_AGENT_MCP_SERVER_ENABLED
            | GET_THREAD_INFERENCE_REQUEST
            | GET_THREAD_INFERENCE_STOP
            | GET_INFERENCE_USAGE
            | GET_USAGE_SUMMARY
            | REFRESH_USAGE_RATES
            | PEER_LINK_NAMES
            | LIST_IGNORED_FILES
            | BROWSE
            | GET_THREAD_TITLES
            | GET_THREAD_LINK_METADATA
            | SEARCH_THREADS
            | SEARCH_THREAD
            | SEARCH_THREAD_STREAM
            | PROJECTS_ENSURE_SCRATCH
            | PROJECTS_CREATE_NEW
            | PROJECTS_CREATE_FROM_THREAD
            | GUEST_SHARE_CREATE
            | GET_TURN_ITEM
            | GET_THREAD_PROJECTION
            | GET_THREAD_FAMILY
            | GET_ARCHIVED_SHELL_SNAPSHOT
            | GET_OLDER_SETTLED_THREADS
            | GET_NATIVE_CHILD_WORK
            | GET_WORKTREE_THREAD_IDS
            | GET_TURN_DIFF
            | GET_FULL_THREAD_DIFF
            | GET_WORKFLOW_SCRIPT
            | LIST_REFS
            | REVIEW_BRANCH_COMMITS
            | GET_DIFF_FILE_CONTENTS
            | ISSUES_LINKED_THREADS
            | PULL_REQUESTS_LINKED_THREADS
            | TASKS_GET_DETAIL
            | TASKS_SUBSCRIBE
            | TASKS_CREATE
            | TASKS_UPDATE
            | TASKS_SET_STATUS
            | TASKS_CLAIM
            | TASKS_CONFIRM
            | TASKS_ASSIGN
            | TASKS_ADD_UPDATE
            | TASKS_DELETE
            | TEAM_WORKSPACE_SAVE
            | TEAM_WORKSPACE_CLAIM_REQUEST
            | TEAM_WORKSPACE_RELEASE_REQUEST
            | TEAM_WORKSPACE_MOVE_TEAM
            | LIST_WEBHOOK_DELIVERIES
            | GET_WEBHOOK_DELIVERY
            | SCHEDULED_TASKS_SUBSCRIBE
            | SCHEDULED_TASKS_UPSERT
            | SCHEDULED_TASKS_SET_ENABLED
            | SCHEDULED_TASKS_DELETE
            | SCHEDULED_TASKS_RUN_NOW
            | SCHEDULED_TASKS_ROTATE_WEBHOOK_TOKEN
            | TEAM_WORKSPACE_GET
            | WORKSPACE_TASK_FOLDER
            | WORKSPACE_LAYOUT_COMMANDS
            | WORKSPACE_APPROVE_LAYOUT_COMMANDS
            | WORKSPACE_LIST_FOLDERS
            | WORKSPACE_SCAN_FOLDERS
            | PROJECTS_WRITE_FILE
            | MARKETPLACE_LIST
            | MARKETPLACE_SUBSCRIBE
            | AGENT_PROFILES_SUBSCRIBE
            | GIT_RUN_STACKED_ACTION
            | PROVIDER_CHATGPT_HANDOFF_SUBSCRIBE
            | AGENT_SESSIONS_SCAN
            | AGENT_SESSIONS_IMPORT
            | ATTACHMENTS_CREATE_UPLOAD_URL
            | ATTACHMENTS_DELETE
            | ASSETS_CREATE_URL
            | ASSETS_PERSIST_CHAT_ATTACHMENTS
            | GET_SETTINGS
            | UPDATE_SETTINGS
            | LIST_TEXT_GENERATOR_MODELS
            | PROVIDER_CHATGPT_RECONNECT_PROFILE
            | SUBSCRIBE_VCS_BRANCH
            | SUBSCRIBE_VCS_STATUS
            | VCS_REFRESH_STATUS
            | VCS_CREATE_REF
            | VCS_INIT
            | VCS_CREATE_WORKTREE
            | VCS_REMOVE_WORKTREE
            | VCS_PULL
            | VCS_SWITCH_REF
            | GIT_RESOLVE_PULL_REQUEST
            | GIT_PREPARE_PULL_REQUEST_THREAD
            | WORKSPACE_ADD_TASK_FOLDER_REPOSITORY
            | SERVER_GET_STORAGE_CLEANUP_REPORT
            | SERVER_RUN_STORAGE_CLEANUP
            | SERVER_GET_DATABASE_STORAGE
            | SERVER_RECLAIM_DATABASE_SPACE
            | SERVER_PREPARE_TRIAGE
    )
}

/// Why a local method hands its request back to Node, for the local RPC log
/// (`rpc_log`). Only the code is recorded, never the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandBack {
    /// The server's collation locale is not ported (`ortres_fs::collation`), and the answer
    /// is ordered by it.
    Locale,
    /// Node sent no git command ortresd can spawn without a shell.
    NoGit,
    /// The database could not be read (not open yet, migrations differ, or locked).
    Db,
    /// A request the routing gate let through but the handler would not answer.
    Gate,
    /// A call ortresd makes to Node failed.
    NodeCall,
    /// The directory is not in a project ortresd may read.
    NotInProject,
    /// Node did not give a git write lease (or the checkout was busy).
    Lease,
    /// Only without Node: another Git action held the lock of a write for as long as that waited.
    Busy,
    /// The port has no answer exactly like Node's for this input.
    Unsupported,
    /// A file or process could not be read.
    Io,
    /// Not classified.
    Other,
}

impl HandBack {
    pub fn code(self) -> &'static str {
        match self {
            Self::Locale => "locale",
            Self::NoGit => "no_git",
            Self::Db => "db",
            Self::Gate => "gate",
            Self::NodeCall => "node_call",
            Self::NotInProject => "not_in_project",
            Self::Lease => "lease",
            Self::Busy => "busy",
            Self::Unsupported => "unsupported",
            Self::Io => "io",
            Self::Other => "other",
        }
    }
}

/// The defect that hands a request back to Node, with its reason. `Other` carries no
/// reason, so `hand_back()` is exactly the defect it always was.
pub fn hand_back_because(reason: HandBack) -> Failure {
    match reason {
        HandBack::Other => Failure::Die(json!({ "_tag": DEFER_TAG })),
        reason => Failure::Die(json!({ "_tag": DEFER_TAG, "reason": reason.code() })),
    }
}

pub fn hand_back() -> Failure {
    hand_back_because(HandBack::Other)
}

/// Whether `failure` is one of [`hand_back_because`].
pub fn is_hand_back(failure: &Failure) -> bool {
    matches!(failure, Failure::Die(defect) if defect["_tag"] == DEFER_TAG)
}

/// A hand-back whose module had no answer like Node's.
fn unsupported() -> Failure {
    hand_back_because(HandBack::Unsupported)
}

/// A port's answer to a locale-sorted method: `None` has no answer like Node's, and
/// `Some(Err(Unsortable))` holds text the collation may order unlike Node.
pub(crate) fn sorted(
    answer: Option<Result<Value, ortres_fs::collation::Unsortable>>,
) -> Result<Value, Failure> {
    match answer {
        Some(Ok(value)) => Ok(value),
        Some(Err(ortres_fs::collation::Unsortable)) => Err(hand_back_because(HandBack::Locale)),
        None => Err(unsupported()),
    }
}

/// A hand-back of a payload `is_local` took but the handler does not read.
pub(crate) fn gate() -> Failure {
    hand_back_because(HandBack::Gate)
}

fn deferral(reply: &FromServer) -> Option<(&RequestId, &Value)> {
    let FromServer::Exit {
        request_id,
        exit: Exit::Failure(reasons),
    } = reply
    else {
        return None;
    };
    match reasons.as_slice() {
        [CauseReason::Die(defect)]
            if defect.get("_tag").and_then(Value::as_str) == Some(DEFER_TAG) =>
        {
            Some((request_id, defect))
        }
        _ => None,
    }
}

/// The request a reply hands back to Node, when it does.
pub fn deferred_request(reply: &FromServer) -> Option<&RequestId> {
    deferral(reply).map(|(request_id, _)| request_id)
}

/// Why a reply hands its request back, when it does: `"other"` when no reason was given.
pub fn deferred_reason(reply: &FromServer) -> Option<&str> {
    deferral(reply).map(|(_, defect)| {
        defect
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or(HandBack::Other.code())
    })
}

/// Drops the reason from a hand-back the client receives (a stream's after its first
/// chunk), so its bytes are the defect Node's clients always got.
pub fn strip_reason(reply: &mut FromServer) {
    let FromServer::Exit {
        exit: Exit::Failure(reasons),
        ..
    } = reply
    else {
        return;
    };
    if let [CauseReason::Die(Value::Object(defect))] = reasons.as_mut_slice()
        && defect.get("_tag").and_then(Value::as_str) == Some(DEFER_TAG)
    {
        defect.remove("reason");
    }
}

fn metadata_json(entry: Option<EntryMetadata>) -> Value {
    match entry {
        None => Value::Null,
        Some(EntryMetadata::Directory) => json!({ "kind": "directory" }),
        Some(EntryMetadata::Other) => json!({ "kind": "other" }),
        Some(EntryMetadata::File {
            byte_length,
            mime_type,
        }) => {
            let mut value = json!({ "kind": "file", "byteLength": byte_length });
            if let Some(mime_type) = mime_type {
                value["mimeType"] = json!(mime_type);
            }
            value
        }
    }
}

fn thread_ids(payload: &Value) -> Vec<String> {
    payload["threadIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_string))
        .collect()
}

/// `getTurnDiff` / `getFullThreadDiff`: the database plan off the runtime, then git.
async fn answer_turn_diff(
    db: Arc<crate::db::Store>,
    git: Arc<Option<String>>,
    request: crate::turn_diff::Request,
) -> Result<Value, Failure> {
    let planned = request.clone();
    let plan = tokio::task::spawn_blocking(move || {
        db.read(|connection| Some(crate::turn_diff::plan(connection, &planned)))
    })
    .await
    .map_err(|join| Failure::Die(json!(join.to_string())))?
    .ok_or_else(|| hand_back_because(HandBack::Db))?
    .ok_or_else(|| request.unread())?;
    let needs_git = matches!(plan, crate::turn_diff::Plan::Diff(_));
    let git = match git.as_ref() {
        Some(git) => git.clone(),
        None if needs_git => return Err(hand_back_because(HandBack::NoGit)),
        None => String::new(),
    };
    match crate::turn_diff::answer(&git, &request, plan).await {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(Failure::Fail(error)),
        None => Err(request.unread()),
    }
}

/// `assets.createUrl`, only where ortresd serves the URLs it signs.
fn with_asset_urls(
    router: Router,
    scopes: &Arc<Vec<String>>,
    assets: Option<&Arc<crate::assets::asset_access::AssetAccess>>,
    db: &Arc<crate::db::Store>,
) -> Router {
    let Some(assets) = assets else {
        return router;
    };
    let scopes = scopes.clone();
    let assets = assets.clone();
    let db = db.clone();
    router.unary(ASSETS_CREATE_URL, move |payload, _| {
        let scopes = scopes.clone();
        let assets = assets.clone();
        let db = db.clone();
        async move {
            let resource =
                crate::assets::asset_url_rpc::read_create_url(&payload).ok_or_else(gate)?;
            require_scope(
                &scopes,
                crate::assets::asset_url_rpc::required_scope(&resource),
            )?;
            crate::assets::asset_host::answer(&assets, db, resource).await
        }
        .boxed()
    })
}

/// Runs a blocking read off the async runtime; `None` hands the request to Node.
async fn read_db(read: impl FnOnce() -> Option<Value> + Send + 'static) -> Result<Value, Failure> {
    match tokio::task::spawn_blocking(read).await {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(unsupported()),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}

/// A read off the async threads that words every failure itself.
async fn read_alone(
    read: impl FnOnce() -> Result<Value, Failure> + Send + 'static,
) -> Result<Value, Failure> {
    let answer = tokio::task::spawn_blocking(read).await;
    answer.unwrap_or_else(|join| Err(Failure::Die(json!(join.to_string()))))
}

/// Why a listing of a project's folder has no answer.
async fn unlisted(
    listing: Listing,
    payload: Value,
    files: Arc<ortres_fs::metadata::MetadataHost>,
) -> Failure {
    let looked = tokio::task::spawn_blocking(move || {
        folder_failures::unlisted(listing, &payload, &files.home, unsupported())
    });
    looked.await.unwrap_or_else(|_| unsupported())
}

/// `read_db` of one database read: the store not read hands back as `Db`, the module's
/// own `None` as `Unsupported`.
async fn read_store(
    db: Arc<crate::db::Store>,
    read: impl FnOnce(&rusqlite::Connection) -> Option<Value> + Send + 'static,
) -> Result<Value, Failure> {
    match tokio::task::spawn_blocking(move || db.read(|connection| Some(read(connection)))).await {
        Ok(Some(Some(value))) => Ok(value),
        Ok(Some(None)) => Err(unsupported()),
        Ok(None) => Err(hand_back_because(HandBack::Db)),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}

/// `read_store` for a locale-sorted answer (see [`sorted`]).
async fn read_sorted_store(
    db: Arc<crate::db::Store>,
    read: impl FnOnce(&rusqlite::Connection) -> Option<Result<Value, ortres_fs::collation::Unsortable>>
    + Send
    + 'static,
) -> Result<Value, Failure> {
    match tokio::task::spawn_blocking(move || db.read(|connection| Some(read(connection)))).await {
        Ok(Some(answer)) => sorted(answer),
        Ok(None) => Err(hand_back_because(HandBack::Db)),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}

/// Methods for one connection, authorized with that session's scopes. `settings_client` is the
/// connection's `readSettingsClient` (ws.ts), read from its upgrade URL.
pub fn router(
    scopes: Vec<String>,
    state: &AppState,
    settings_client: crate::server_settings::SettingsClient,
) -> Router {
    let files = state.files.clone();
    let db = state.db.clone();
    let git = state.git.clone();
    let collation_ported = state.collation_ported;
    let browse_scopes = scopes.clone();
    let browse_files = files.clone();
    let scopes = Arc::new(scopes);
    let ignored_scopes = scopes.clone();
    let refs_scopes = scopes.clone();
    let refs_git = git.clone();
    let commits_scopes = scopes.clone();
    let commits_git = git.clone();
    let bounds = ClientBounds::of(state);
    let commits_bounds = bounds.clone();
    let contents_bounds = bounds.clone();
    let read_bounds = bounds;
    let contents_scopes = scopes.clone();
    let contents_git = git.clone();
    let contents_files = files.clone();
    let ignored_files = files.clone();
    let inference_scopes = scopes.clone();
    let inference_stop_scopes = scopes.clone();
    let usage_scopes = scopes.clone();
    let usage_summary_scopes = scopes.clone();
    let usage_summary_settings = state.settings.clone();
    let usage_summary_files = state.files.clone();
    let usage_summary_db = state.db.clone();
    let usage_summary_vcs = state.vcs.clone();
    let usage_summary_state = Arc::new(crate::usage_state::UsageState::default());
    let refresh_rates_scopes = scopes.clone();
    let refresh_rates_cache = Arc::new(crate::server_refresh_usage_rates::RatesCache::default());
    let refresh_rates_state_dir = state.files.server.state_dir.clone();
    let usage_db = db.clone();
    let peer_scopes = scopes.clone();
    let peer_db = db.clone();
    let titles_scopes = scopes.clone();
    let titles_db = db.clone();
    let thread_search_scopes = scopes.clone();
    let thread_search_db = db.clone();
    let link_scopes = scopes.clone();
    let link_db = db.clone();
    let turn_item_scopes = scopes.clone();
    let turn_item_db = db.clone();
    let is_alone = state.vcs.node().answers_here();
    let projection_scopes = scopes.clone();
    let projection_db = db.clone();
    let family_scopes = scopes.clone();
    let family_db = db.clone();
    let archived_scopes = scopes.clone();
    let archived_db = db.clone();
    let archived_identities = state.source_control.as_ref().map(|services| {
        Arc::clone(&services.repository_identities)
            as Arc<dyn crate::project::project_enrichment_service::RepositoryIdentityResolver>
    });
    let older_scopes = scopes.clone();
    let older_db = db.clone();
    let native_child_scopes = scopes.clone();
    let native_child_db = db.clone();
    let worktree_thread_scopes = scopes.clone();
    let worktree_thread_db = db.clone();
    let turn_diff_scopes = scopes.clone();
    let turn_diff_db = db.clone();
    let turn_diff_git = git.clone();
    let full_diff_scopes = scopes.clone();
    let full_diff_db = db.clone();
    let full_diff_git = git.clone();
    let issue_scopes = scopes.clone();
    let issue_db = db.clone();
    let pr_link_scopes = scopes.clone();
    let pr_link_db = db.clone();
    let task_scopes = scopes.clone();
    let task_db = db.clone();
    let webhook_scopes = scopes.clone();
    let webhook_db = db.clone();
    let delivery_scopes = scopes.clone();
    let delivery_db = db.clone();
    let team_scopes = scopes.clone();
    let team_db = db.clone();
    let task_folder_scopes = scopes.clone();
    let task_folder_db = db.clone();
    let layout_scopes = scopes.clone();
    let layout_db = db.clone();
    let folders_scopes = scopes.clone();
    let folders_db = db.clone();
    let folders_files = state.files.clone();
    let marketplace_scopes = scopes.clone();
    let marketplace = state.marketplace.clone();
    let marketplace_manager = Arc::clone(&state.marketplace_manager);
    let script_scopes = scopes.clone();
    let script_files = files.clone();
    let metadata_scopes = scopes.clone();
    let read_scopes = scopes.clone();
    let read_files = files.clone();
    let search_scopes = scopes.clone();
    let search_files = files.clone();
    let search_git = git.clone();
    let search_indexes = state.search_indexes.clone();
    let list_files = files.clone();
    let list_git = git.clone();
    let list_indexes = state.search_indexes.clone();
    let get_settings_scopes = scopes.clone();
    let get_settings_source = state.settings.clone();
    let get_settings_node = Arc::clone(state.vcs.node());
    let probe_scopes = scopes.clone();
    let branch_scopes = scopes.clone();
    let branch_vcs = state.vcs.clone();
    let status_scopes = scopes.clone();
    let status_vcs = state.vcs.clone();
    let refresh_status_scopes = scopes.clone();
    let refresh_status_vcs = state.vcs.clone();
    let create_ref_scopes = scopes.clone();
    let create_ref_vcs = state.vcs.clone();
    let create_ref_git = git.clone();
    let init_scopes = scopes.clone();
    let init_vcs = state.vcs.clone();
    let create_worktree_scopes = scopes.clone();
    let create_worktree_vcs = state.vcs.clone();
    let create_worktree_git = git.clone();
    let create_worktree_tables = state.tables.clone();
    let remove_worktree_scopes = scopes.clone();
    let remove_worktree_vcs = state.vcs.clone();
    let remove_worktree_git = git.clone();
    let remove_worktree_tables = state.tables.clone();
    let pull_scopes = scopes.clone();
    let pull_vcs = state.vcs.clone();
    let pull_git = git.clone();
    let switch_ref_scopes = scopes.clone();
    let switch_ref_vcs = state.vcs.clone();
    let switch_ref_git = git.clone();
    let upload_url_scopes = scopes.clone();
    let upload_url_dirs = files.clone();
    let delete_attachment_scopes = scopes.clone();
    let delete_attachment_dirs = files.clone();
    let persist_attachment_scopes = scopes.clone();
    let persist_attachment_dirs = files.clone();
    let lifecycle_scopes = scopes.clone();
    let subscribe_scopes = scopes.clone();
    let subscribe_tables = state.tables.clone();
    let subscribe_db = state.db.clone();
    let lifecycle = state.lifecycle.clone();
    let router = with_table_writes(Router::new(), &scopes, state);
    let router = with_asset_urls(router, &scopes, state.assets.as_ref(), &state.db);
    let router = with_issues(router, &scopes, state.source_control.as_ref());
    let router = with_repositories(router, &scopes, state.source_control_rpc.as_ref());
    let router = with_pull_request_lookup(
        router,
        &scopes,
        state.source_control.as_ref(),
        state.vcs.node(),
    );
    let router = with_pull_requests(router, &scopes, state.pull_requests.as_ref());
    let router = review_guides::client_routes(router, &scopes, &review_guides::REVIEW_GUIDES);
    let router = with_pull_request_thread(
        router,
        &scopes,
        state.source_control.as_ref(),
        &state.vcs,
        git.clone(),
    );
    let router = crate::git_run_stacked_action::mount(
        router,
        &scopes,
        state.source_control.as_ref(),
        &state.vcs,
        git.clone(),
    );
    let router = with_project_clones(router, &scopes, state.project_clones.as_ref());
    let router = with_devices(router, &scopes, state);
    let router = with_chat_gpt_handoff(router, &scopes, state.vcs.node());
    // `settings.json` is in the state directory, which is in the base directory.
    let base_dir = state
        .settings
        .path
        .ancestors()
        .nth(2)
        .map(std::path::Path::to_path_buf);
    let router = crate::server_update_settings::route(
        router,
        &scopes,
        state.vcs.node(),
        &state.settings,
        settings_client,
    );
    let router = relay_client_rpc::routes(router, &scopes, base_dir, state.settings.managed_policy);
    let router =
        crate::shell_open_in_editor::route(router, &scopes, crate::shell_open_in_editor::launcher);
    let router = crate::terminal_rpc::client_routes(
        router,
        &crate::terminal_rpc::TERMINALS,
        &scopes,
        state.vcs.node(),
    );
    let router = preview_sessions::client_routes(router, &scopes, state.vcs.node());
    let router = client_methods::routes(router, &scopes);
    let router = project_methods::routes(router, &scopes);
    let router = import_session::routes(router, &scopes, state.vcs.node());
    let router = card_methods::routes(router, &scopes, &state.files.server.secrets_dir);
    let router = agent_sessions::routes(
        router,
        &scopes,
        &state.settings,
        &state.db,
        state.vcs.node(),
    );
    let caller = Arc::new(crate::server_get_config::Caller {
        node: Arc::clone(state.vcs.node()),
        settings: Arc::clone(&state.settings),
        settings_client,
        folders: Arc::clone(&state.project_folders),
        sources: Box::new(project_sources(state)),
    });
    let router = crate::server_get_config::routes(router, &scopes, Arc::clone(&caller));
    let router = crate::subscribe_server_config::routes(router, &scopes, caller);
    let router = crate::server_refresh_providers::routes(router, &scopes, state.vcs.node());
    with_environment_tools(router, &scopes, state)
        .stream(SUBSCRIBE_SERVER_LIFECYCLE, move |_, _| {
            if let Err(failure) = require_scope(&lifecycle_scopes, "orchestration:read") {
                return futures::stream::once(async { Err(failure) }).boxed();
            }
            lifecycle.subscribe().map(Ok).boxed()
        })
        .stream(SUBSCRIBE_VCS_STATUS, move |payload, _| {
            if let Err(failure) = require_scope(&status_scopes, "orchestration:read") {
                return futures::stream::once(async { Err(failure) }).boxed();
            }
            let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
            let include_remote = payload.get("includeRemote") != Some(&Value::Bool(false));
            crate::vcs_status::owner::stream_status(status_vcs.clone(), cwd, include_remote)
        })
        .unary(VCS_REFRESH_STATUS, move |payload, _| {
            let scopes = refresh_status_scopes.clone();
            let vcs = refresh_status_vcs.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                let local_only = payload.get("localOnly") == Some(&Value::Bool(true));
                match crate::vcs_status::owner::refresh_status(&vcs, cwd.clone(), local_only).await
                {
                    Ok(status) => Ok(status),
                    Err(_) => {
                        let operation = crate::vcs_status::owner::LOCAL_STATUS;
                        Err(refusals::unread(operation, &cwd, unsupported()).await)
                    }
                }
            }
            .boxed()
        })
        .unary(VCS_CREATE_REF, move |payload, _| {
            let scopes = create_ref_scopes.clone();
            let vcs = create_ref_vcs.clone();
            let git = create_ref_git.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                let git = git
                    .as_deref()
                    .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
                let answer = crate::vcs_write::create_ref(&vcs, git, &payload).await;
                refusals::settle("GitWorkflowService.createRef", &payload, answer).await
            }
            .boxed()
        })
        .unary(VCS_INIT, move |payload, _| {
            let scopes = init_scopes.clone();
            let vcs = init_vcs.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                crate::vcs_write::init(&vcs, &payload).await
            }
            .boxed()
        })
        .unary(VCS_CREATE_WORKTREE, move |payload, _| {
            let scopes = create_worktree_scopes.clone();
            let vcs = create_worktree_vcs.clone();
            let git = create_worktree_git.clone();
            let tables = create_worktree_tables.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                let git = git
                    .as_deref()
                    .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
                let answer =
                    crate::vcs_write::create_worktree(&vcs, git, &payload, &tables, &scopes).await;
                refusals::settle("GitWorkflowService.createWorktree", &payload, answer).await
            }
            .boxed()
        })
        .unary(VCS_REMOVE_WORKTREE, move |payload, _| {
            let scopes = remove_worktree_scopes.clone();
            let vcs = remove_worktree_vcs.clone();
            let git = remove_worktree_git.clone();
            let tables = remove_worktree_tables.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                let git = git
                    .as_deref()
                    .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
                let answer =
                    crate::vcs_write::remove_worktree(&vcs, git, &payload, &tables, &scopes).await;
                refusals::settle("GitWorkflowService.removeWorktree", &payload, answer).await
            }
            .boxed()
        })
        .unary(VCS_PULL, move |payload, _| {
            let scopes = pull_scopes.clone();
            let vcs = pull_vcs.clone();
            let git = pull_git.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                let git = git
                    .as_deref()
                    .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
                let answer = crate::vcs_write::pull(&vcs, git, &payload).await;
                refusals::settle("GitWorkflowService.pullCurrentBranch", &payload, answer).await
            }
            .boxed()
        })
        .unary(VCS_SWITCH_REF, move |payload, _| {
            let scopes = switch_ref_scopes.clone();
            let vcs = switch_ref_vcs.clone();
            let git = switch_ref_git.clone();
            async move {
                require_scope(&scopes, "source-control:write")?;
                let git = git
                    .as_deref()
                    .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
                let answer = crate::vcs_write::switch_ref(&vcs, git, &payload).await;
                refusals::settle("GitWorkflowService.switchRef", &payload, answer).await
            }
            .boxed()
        })
        .stream(SUBSCRIBE_VCS_BRANCH, move |payload, _| {
            if let Err(failure) = require_scope(&branch_scopes, "orchestration:read") {
                return futures::stream::once(async { Err(failure) }).boxed();
            }
            let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
            crate::vcs_branch::stream_branch_status(branch_vcs.clone(), cwd)
        })
        .unary(SEARCH_ENTRIES, move |payload, _| {
            let scopes = search_scopes.clone();
            let files = search_files.clone();
            let git = search_git.clone();
            let indexes = search_indexes.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let Some(git) = git.as_deref() else {
                    return Err(hand_back_because(HandBack::NoGit));
                };
                let input = crate::file_search::parse_input(&payload).ok_or_else(gate)?;
                let found = crate::file_search::search(&indexes, git, &files.home, &input).await;
                match found.as_ref().and_then(crate::file_search::to_json) {
                    Some(found) => Ok(found),
                    None => Err(unlisted(Listing::Search, payload, files).await),
                }
            }
            .boxed()
        })
        .unary(MARKETPLACE_LIST, move |_, _| {
            let scopes = marketplace_scopes.clone();
            let (marketplace, manager) = (marketplace.clone(), Arc::clone(&marketplace_manager));
            async move {
                require_scope(&scopes, "orchestration:read")?;
                if ortres_fs::collation::alone() {
                    return manager.list().await.map_err(Failure::from);
                }
                // `checkedAt` is the clock, which may differ from Node's by the time between them.
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| hand_back())?
                    .as_millis() as f64;
                read_db(move || crate::marketplace::answer(&marketplace, now)).await
            }
            .boxed()
        })
        .unary(BROWSE, move |payload, _| {
            let scopes = browse_scopes.clone();
            let files = browse_files.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                tokio::task::spawn_blocking(move || {
                    let partial_path = payload["partialPath"].as_str().unwrap_or_default();
                    let cwd = payload["cwd"].as_str();
                    if ortres_fs::collation::alone() {
                        return ortres_fs::browse::browse_alone(partial_path, cwd, &files.home)
                            .map_err(|reason| folder_failures::unbrowsed(&payload, reason));
                    }
                    sorted(ortres_fs::browse::browse(partial_path, cwd, &files.home))
                })
                .await
                .unwrap_or_else(|_| Err(unsupported()))
            }
            .boxed()
        })
        .unary(LIST_REFS, move |payload, _| {
            let scopes = refs_scopes.clone();
            let git = refs_git.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let Some(git) = git.as_deref() else {
                    return Err(hand_back_because(HandBack::NoGit));
                };
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                match crate::list_refs::answer(git, &payload).await {
                    None if ortres_fs::collation::alone() => {
                        let cwd = payload["cwd"].as_str().unwrap_or_default();
                        Err(refusals::unlisted_refs(cwd).await)
                    }
                    listed => sorted(listed),
                }
            }
            .boxed()
        })
        .unary(REVIEW_BRANCH_COMMITS, move |payload, _| {
            let scopes = commits_scopes.clone();
            let git = commits_git.clone();
            let bounds = commits_bounds.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let Some(git) = git.as_deref() else {
                    return Err(hand_back_because(HandBack::NoGit));
                };
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                bounds.review(BRANCH_COMMITS, &cwd).await?;
                crate::review_commits::answer(git, &cwd, payload["baseRef"].as_str())
                    .await
                    .ok_or_else(|| bounds.unread(BRANCH_COMMITS, &cwd))
            }
            .boxed()
        })
        .unary(GET_DIFF_FILE_CONTENTS, move |payload, _| {
            let scopes = contents_scopes.clone();
            let git = contents_git.clone();
            let bounds = contents_bounds.clone();
            let files = contents_files.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let Some(git) = git.as_deref() else {
                    return Err(hand_back_because(HandBack::NoGit));
                };
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                bounds.review(DIFF_CONTENTS, &cwd).await?;
                crate::diff_contents::answer(git, &payload, &files.server)
                    .await
                    .ok_or_else(|| bounds.unread(DIFF_CONTENTS, &cwd))
            }
            .boxed()
        })
        .unary(LIST_IGNORED_FILES, move |payload, _| {
            let scopes = ignored_scopes.clone();
            let files = ignored_files.clone();
            let git = git.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let Some(git) = git.as_deref() else {
                    return Err(hand_back_because(HandBack::NoGit));
                };
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                let query = payload["query"].as_str().unwrap_or_default().to_string();
                let looked = files.clone();
                let root = tokio::task::spawn_blocking(move || {
                    ortres_fs::ignored::workspace_root(&cwd, &looked.home)
                })
                .await
                .ok()
                .flatten();
                let Some(root) = root else {
                    return Err(unlisted(Listing::Entries, payload, files).await);
                };
                let stdout = match crate::git::run(
                    git,
                    ortres_fs::ignored::GIT_ARGS,
                    &root,
                    std::time::Duration::from_secs(10),
                    4 * 1024 * 1024,
                )
                .await
                {
                    crate::git::GitRun::Output(stdout) => stdout,
                    crate::git::GitRun::Failed => return Ok(ortres_fs::ignored::empty()),
                    crate::git::GitRun::Defer if ortres_fs::collation::alone() => {
                        return Ok(ortres_fs::ignored::empty());
                    }
                    crate::git::GitRun::Defer => return Err(hand_back_because(HandBack::Io)),
                };
                tokio::task::spawn_blocking(move || {
                    ortres_fs::ignored::select(&stdout, &query, &root)
                })
                .await
                .ok()
                .flatten()
                .ok_or_else(unsupported)
            }
            .boxed()
        })
        .unary(GET_WORKFLOW_SCRIPT, move |payload, _| {
            let scopes = script_scopes.clone();
            let files = script_files.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let script_path = payload["scriptPath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                tokio::task::spawn_blocking(move || {
                    ortres_fs::workflow_script::read(&script_path, &files.home)
                })
                .await
                .map_err(|join| Failure::Die(json!(join.to_string())))?
                .map_err(|unread| {
                    if ortres_fs::collation::alone() {
                        folder_failures::unread_script(&unread)
                    } else {
                        unsupported()
                    }
                })
            }
            .boxed()
        })
        .unary(GET_THREAD_TITLES, move |payload, _| {
            let scopes = titles_scopes.clone();
            let db = titles_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let ids = thread_ids(&payload);
                read_store(db, move |connection| {
                    crate::thread_titles::titles_answer(connection, &ids)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_THREAD_LINK_METADATA, move |payload, _| {
            let scopes = link_scopes.clone();
            let db = link_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let ids = thread_ids(&payload);
                read_store(db, move |connection| {
                    crate::thread_titles::link_metadata_answer(connection, &ids)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_THREAD_FAMILY, move |payload, _| {
            let scopes = family_scopes.clone();
            let db = family_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let thread_id = payload["threadId"].as_str().unwrap_or_default().to_string();
                read_store(db, move |connection| {
                    crate::shell_snapshot_rpcs::thread_family(connection, &thread_id)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_ARCHIVED_SHELL_SNAPSHOT, move |_payload, _| {
            let scopes = archived_scopes.clone();
            let db = archived_db.clone();
            let identities = archived_identities.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let answer =
                    read_store(db, crate::shell_snapshot_rpcs::archived_shell_snapshot).await?;
                crate::shell_snapshot_rpcs::add_repository_identities(answer, identities)
                    .await
                    .ok_or_else(unsupported)
            }
            .boxed()
        })
        .unary(GET_OLDER_SETTLED_THREADS, move |payload, _| {
            let scopes = older_scopes.clone();
            let db = older_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let Some(query) = crate::older_settled::parse_input(&payload) else {
                    return Err(gate());
                };
                read_store(db, move |connection| {
                    crate::shell_snapshot_rpcs::older_settled_page(connection, &query)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_NATIVE_CHILD_WORK, move |payload, _| {
            let scopes = native_child_scopes.clone();
            let db = native_child_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let Some(thread_id) = payload
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    return Err(gate());
                };
                read_store(db, move |connection| {
                    crate::orchestration_get_native_child_work::answer(connection, &thread_id)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_WORKTREE_THREAD_IDS, move |payload, _| {
            let scopes = worktree_thread_scopes.clone();
            let db = worktree_thread_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let Some(worktree_path) = payload
                    .get("worktreePath")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    return Err(gate());
                };
                read_store(db, move |connection| {
                    crate::orchestration_get_worktree_thread_ids::answer(connection, &worktree_path)
                })
                .await
            }
            .boxed()
        })
        .unary(SEARCH_THREADS, move |payload, _| {
            let scopes = thread_search_scopes.clone();
            let db = thread_search_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let request =
                    crate::thread_search_rpcs::parse_search_threads(&payload).ok_or_else(gate)?;
                let now = crate::thread_search_rpcs::now_ms();
                read_sorted_store(db, move |connection| {
                    crate::thread_search_rpcs::search_threads_rpc_answer(connection, &request, now)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_THREAD_PROJECTION, move |payload, _| {
            let scopes = projection_scopes.clone();
            let db = projection_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let thread_id = payload["threadId"].as_str().unwrap_or_default().to_string();
                let asked = thread_id.clone();
                let answer = tokio::task::spawn_blocking(move || {
                    db.read(|connection| {
                        Some(crate::thread_projection_rpcs::answer(connection, &asked))
                    })
                })
                .await
                .map_err(|join| Failure::Die(json!(join.to_string())))?;
                match answer {
                    Some(Some(Ok(projection))) => Ok(projection),
                    Some(Some(Err(error))) => Err(Failure::Fail(error)),
                    _ if is_alone => client_methods::thread_projection(&thread_id).await,
                    Some(None) => Err(unsupported()),
                    None => Err(hand_back_because(HandBack::Db)),
                }
            }
            .boxed()
        })
        .unary(GET_TURN_ITEM, move |payload, _| {
            let scopes = turn_item_scopes.clone();
            let db = turn_item_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let thread_id = payload["threadId"].as_str().unwrap_or_default().to_string();
                let item_id = payload["itemId"].as_str().unwrap_or_default().to_string();
                if is_alone {
                    return client_methods::turn_item(&thread_id, &item_id).await;
                }
                read_store(db, move |connection| {
                    crate::turn_item::answer(connection, &thread_id, &item_id)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_TURN_DIFF, move |payload, _| {
            let scopes = turn_diff_scopes.clone();
            let db = turn_diff_db.clone();
            let git = turn_diff_git.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let request = crate::turn_diff::Request::turn(&payload).ok_or_else(gate)?;
                // Files are ordered by `localeCompare` (apps/server/src/checkpointing/Diffs.ts:34).
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                answer_turn_diff(db, git, request).await
            }
            .boxed()
        })
        .unary(GET_FULL_THREAD_DIFF, move |payload, _| {
            let scopes = full_diff_scopes.clone();
            let db = full_diff_db.clone();
            let git = full_diff_git.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let request = crate::turn_diff::Request::full_thread(&payload).ok_or_else(gate)?;
                // Files are ordered by `localeCompare` (apps/server/src/checkpointing/Diffs.ts:34).
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                answer_turn_diff(db, git, request).await
            }
            .boxed()
        })
        .unary(LIST_WEBHOOK_DELIVERIES, move |payload, _| {
            let scopes = webhook_scopes.clone();
            let db = webhook_db.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let task_id = payload["id"].as_str().unwrap_or_default().to_string();
                let accept_any = payload["acceptAnyOutcome"].as_bool() == Some(true);
                read_store(db, move |connection| {
                    crate::webhook_deliveries::list(connection, &task_id, accept_any)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_WEBHOOK_DELIVERY, move |payload, _| {
            let scopes = delivery_scopes.clone();
            let db = delivery_db.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let task_id = payload["id"].as_str().unwrap_or_default().to_string();
                let delivery_id = payload["deliveryId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let accept_any = payload["acceptAnyOutcome"].as_bool() == Some(true);
                read_store(db, move |connection| {
                    crate::webhook_deliveries::get(connection, &task_id, &delivery_id, accept_any)
                })
                .await
            }
            .boxed()
        })
        .unary(WORKSPACE_TASK_FOLDER, move |payload, _| {
            let scopes = task_folder_scopes.clone();
            let db = task_folder_db.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let target = payload["worktreePath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if ortres_fs::collation::alone() {
                    return read_alone(move || folder_answers::task_folder(&db, &target)).await;
                }
                read_db(move || {
                    let candidates = crate::task_folder::candidates(&target)?;
                    db.read(|connection| {
                        crate::task_folder::task_folder_answer(connection, &candidates)
                    })
                })
                .await
            }
            .boxed()
        })
        .unary(WORKSPACE_LAYOUT_COMMANDS, move |payload, _| {
            let scopes = layout_scopes.clone();
            let db = layout_db.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let project_id = payload["projectId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if ortres_fs::collation::alone() {
                    let read = move || folder_answers::layout_commands(&db, &project_id);
                    return read_alone(read).await;
                }
                read_store(db, move |connection| {
                    crate::task_folder::layout_commands_answer(connection, &project_id)
                })
                .await
            }
            .boxed()
        })
        .unary(WORKSPACE_LIST_FOLDERS, move |payload, _| {
            let scopes = folders_scopes.clone();
            let (db, files) = (folders_db.clone(), folders_files.clone());
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let project_id = payload["projectId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if ortres_fs::collation::alone() {
                    let read = move || folder_answers::list_folders(&db, &project_id, &files.home);
                    return read_alone(read).await;
                }
                read_db(move || {
                    let project = db.read(|connection| {
                        crate::list_folders::read_project(connection, &project_id)
                    })?;
                    crate::list_folders::answer(&project)
                })
                .await
            }
            .boxed()
        })
        .unary(TASKS_GET_DETAIL, move |payload, _| {
            let scopes = task_scopes.clone();
            let db = task_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let id = payload["id"].as_str().unwrap_or_default().to_string();
                read_store(db, move |connection| {
                    crate::task_detail::answer(connection, &id)
                })
                .await
            }
            .boxed()
        })
        .stream(TASKS_SUBSCRIBE, move |payload, _| {
            let input = require_scope(&subscribe_scopes, "orchestration:read").and_then(|()| {
                crate::task_input::list_input(&payload)
                    .ok_or_else(|| hand_back_because(HandBack::Gate))
            });
            match input {
                Ok(input) => crate::task_service::subscribe_list(
                    subscribe_tables.clone(),
                    subscribe_db.clone(),
                    input,
                ),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            }
        })
        .unary(ATTACHMENTS_CREATE_UPLOAD_URL, move |payload, _| {
            let scopes = upload_url_scopes.clone();
            let dirs = upload_url_dirs.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                crate::attachments_create_upload_url::answer(
                    payload,
                    dirs.server.state_dir.clone(),
                    dirs.server.secrets_dir.clone(),
                )
                .await
            }
            .boxed()
        })
        .unary(ASSETS_PERSIST_CHAT_ATTACHMENTS, move |payload, _| {
            let scopes = persist_attachment_scopes.clone();
            let dirs = persist_attachment_dirs.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                crate::assets_persist_chat_attachments::answer(
                    payload,
                    dirs.server.state_dir.clone(),
                )
                .await
            }
            .boxed()
        })
        .unary(ATTACHMENTS_DELETE, move |payload, _| {
            let scopes = delete_attachment_scopes.clone();
            let dirs = delete_attachment_dirs.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let state_dir = dirs.server.state_dir.clone();
                crate::attachments_delete::answer(&payload, state_dir, is_alone).await
            }
            .boxed()
        })
        .unary(TEAM_WORKSPACE_GET, move |payload, _| {
            let scopes = team_scopes.clone();
            let db = team_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                read_store(db, move |connection| {
                    crate::team_workspace::answer(connection, &payload)
                })
                .await
            }
            .boxed()
        })
        .unary(ISSUES_LINKED_THREADS, move |payload, _| {
            let scopes = issue_scopes.clone();
            let db = issue_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                read_store(db, move |connection| {
                    crate::linked_threads::answer(connection, &payload)
                })
                .await
            }
            .boxed()
        })
        .unary(PULL_REQUESTS_LINKED_THREADS, move |payload, _| {
            let scopes = pr_link_scopes.clone();
            let db = pr_link_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                read_store(db, move |connection| {
                    crate::pr_linked_threads::answer(connection, &payload)
                })
                .await
            }
            .boxed()
        })
        .unary(SERVER_PROBE, move |_, _| {
            let scopes = probe_scopes.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                Ok(crate::server_probe::answer())
            }
            .boxed()
        })
        .unary(GET_SETTINGS, move |_, _| {
            let scopes = get_settings_scopes.clone();
            let settings = get_settings_source.clone();
            let node = Arc::clone(&get_settings_node);
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let here = crate::server_settings::ask_owner(
                    &node,
                    GET_SETTINGS,
                    &json!({}),
                    settings_client,
                );
                if let Some(answer) = here {
                    return answer.await;
                }
                read_db(move || {
                    crate::server_settings::get_settings(
                        &settings.path,
                        settings.managed_policy,
                        settings_client,
                    )
                })
                .await
            }
            .boxed()
        })
        .unary(PEER_LINK_NAMES, move |_, _| {
            let scopes = peer_scopes.clone();
            let db = peer_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|since| i64::try_from(since.as_millis()).ok());
                read_store(db, move |connection| {
                    crate::peer_links::names(connection, now?)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_INFERENCE_USAGE, move |payload, _| {
            let scopes = usage_scopes.clone();
            let db = usage_db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                // `localeCompare` orders the rows; only ported collations answer.
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                let window = payload["window"].as_str().unwrap_or_default().to_string();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|since| i64::try_from(since.as_millis()).ok());
                read_sorted_store(db, move |connection| {
                    crate::inference::usage(connection, &window, now?)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_USAGE_SUMMARY, move |payload, _| {
            let scopes = usage_summary_scopes.clone();
            let sources = crate::usage_instances::SummarySources {
                settings: usage_summary_settings.clone(),
                files: usage_summary_files.clone(),
                db: usage_summary_db.clone(),
                node: usage_summary_vcs.node().clone(),
                state: usage_summary_state.clone(),
            };
            async move {
                require_scope(&scopes, "diagnostics:read")?;
                if let Some(error) = crate::usage_summary::window_error(&payload) {
                    return Err(Failure::Fail(error));
                }
                // Buckets and source files are ordered by `localeCompare`
                // (usageAggregation.ts, antigravityUsageReader.ts); `None` below also covers a
                // key `ortres_fs::collation::sortable` refuses.
                if !collation_ported {
                    return Err(hand_back_because(HandBack::Locale));
                }
                crate::usage_instances::answer(payload, sources)
                    .await
                    .ok_or_else(unsupported)
            }
            .boxed()
        })
        .unary(REFRESH_USAGE_RATES, move |_payload, _| {
            let scopes = refresh_rates_scopes.clone();
            let cache = refresh_rates_cache.clone();
            let state_dir = refresh_rates_state_dir.clone();
            async move {
                require_scope(&scopes, "diagnostics:read")?;
                tokio::task::spawn_blocking(move || cache.pricing(&state_dir))
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(unsupported)
            }
            .boxed()
        })
        .unary(GET_THREAD_INFERENCE_REQUEST, move |payload, _| {
            let scopes = inference_scopes.clone();
            let db = db.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                let thread_id = payload["threadId"].as_str().unwrap_or_default().to_string();
                read_store(db, move |connection| {
                    latest_for_thread(connection, &thread_id)
                })
                .await
            }
            .boxed()
        })
        .unary(GET_THREAD_INFERENCE_STOP, move |_, _| {
            let scopes = inference_stop_scopes.clone();
            async move {
                require_scope(&scopes, "orchestration:read")?;
                // Forwarded until Rust records stops: a fresh local instance would always answer null.
                Err(hand_back_because(HandBack::Unsupported))
            }
            .boxed()
        })
        .unary(READ_FILE, move |payload, _| {
            let scopes = read_scopes.clone();
            let files = read_files.clone();
            let bounds = read_bounds.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                let relative_path = payload["relativePath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let allow_missing = payload["allowMissing"].as_bool().unwrap_or(false);
                match tokio::task::spawn_blocking(move || {
                    read_file(&cwd, &relative_path, allow_missing, &files)
                })
                .await
                {
                    Ok(answer) => {
                        read_file_json(answer).map_err(|failure| bounds.not_read(&payload, failure))
                    }
                    Err(join) => Err(Failure::Die(json!(join.to_string()))),
                }
            }
            .boxed()
        })
        .unary(GET_METADATA, move |payload, _| {
            let scopes = metadata_scopes.clone();
            let files = files.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                let paths: Vec<String> = payload["paths"]
                    .as_array()
                    .map(|paths| {
                        paths
                            .iter()
                            .filter_map(|path| path.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                match tokio::task::spawn_blocking(move || get_metadata(&paths, &files)).await {
                    Ok(entries) => Ok(json!({
                        "entries": entries.into_iter().map(metadata_json).collect::<Vec<_>>()
                    })),
                    Err(join) => Err(Failure::Die(json!(join.to_string()))),
                }
            }
            .boxed()
        })
        .unary(LIST_ENTRIES, move |payload, _| {
            let scopes = scopes.clone();
            let files = list_files.clone();
            let git = list_git.clone();
            let indexes = list_indexes.clone();
            async move {
                require_scope(&scopes, "filesystem:read")?;
                if !payload["directoryPath"].is_string() {
                    // `localeCompare` orders the listing; other locales go to Node.
                    let Some(git) = git.as_deref() else {
                        return Err(hand_back_because(HandBack::NoGit));
                    };
                    if !collation_ported {
                        return Err(hand_back_because(HandBack::Locale));
                    }
                    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
                    let listed = crate::file_search::list(&indexes, git, &files.home, cwd).await;
                    let listed = listed
                        .map(|found| found.map(|found| crate::file_search::to_json(&found)))
                        .and_then(Result::transpose);
                    return match listed {
                        None => Err(unlisted(Listing::Entries, payload, files).await),
                        listed => sorted(listed),
                    };
                }
                let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
                let directory_path = payload["directoryPath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let git = git.as_deref().map(str::to_string);
                match tokio::task::spawn_blocking(move || {
                    list_entries::list(git.as_deref(), &cwd, &directory_path)
                })
                .await
                {
                    Ok(Ok(value)) => Ok(value),
                    Ok(Err(error)) => Err(Failure::Fail(error)),
                    Err(join) => Err(Failure::Die(json!(join.to_string()))),
                }
            }
            .boxed()
        })
}

/// The writes of `TaskService` and `TeamWorkspaceService`, to the tables ortresd owns.
fn is_issue_method(tag: &str) -> bool {
    crate::issue::issue_rpc::METHODS
        .iter()
        .any(|(method, _)| *method == tag)
}

/// Registered whatever the server can answer: without services every request goes back to Node.
pub(crate) fn with_issues(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    services: Option<&Arc<SourceControlServices>>,
) -> Router {
    for (tag, scope) in crate::issue::issue_rpc::METHODS {
        let scopes = scopes.clone();
        let services = services.cloned();
        router = router.unary(tag, move |payload, _| match require_scope(&scopes, scope) {
            Ok(()) => issue_answer(services.clone(), tag, payload),
            Err(failure) => std::future::ready(Err(failure)).boxed(),
        });
    }
    router
}

/// A frame of its own, so the router's closure holds only the box.
fn issue_answer(
    services: Option<Arc<SourceControlServices>>,
    tag: &'static str,
    payload: Value,
) -> BoxFuture<'static, Result<Value, Failure>> {
    async move {
        let services = services.ok_or_else(hand_back)?;
        services.issue_call(tag, payload).await
    }
    .boxed()
}

fn is_repository_method(tag: &str) -> bool {
    source_control_rpc::METHODS
        .iter()
        .any(|(method, _)| *method == tag)
}

pub(crate) fn with_repositories(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    rpc: Option<&SourceControlRpc>,
) -> Router {
    for (tag, scope) in source_control_rpc::METHODS {
        let scopes = scopes.clone();
        let rpc = rpc.cloned();
        router = router.unary(tag, move |payload, _| match require_scope(&scopes, scope) {
            Ok(()) => repository_answer(rpc.clone(), tag, payload),
            Err(failure) => std::future::ready(Err(failure)).boxed(),
        });
    }
    router
}

fn repository_answer(
    rpc: Option<SourceControlRpc>,
    tag: &'static str,
    payload: Value,
) -> BoxFuture<'static, Result<Value, Failure>> {
    async move {
        let rpc = rpc.ok_or_else(hand_back)?;
        source_control_rpc::call(tag, payload, &rpc).await
    }
    .boxed()
}

fn with_pull_request_lookup(
    router: Router,
    scopes: &Arc<Vec<String>>,
    services: Option<&Arc<SourceControlServices>>,
    node: &Arc<NodeCalls>,
) -> Router {
    let (scopes, services, node) = (scopes.clone(), services.cloned(), node.clone());
    router.unary(GIT_RESOLVE_PULL_REQUEST, move |payload, _| {
        let (scopes, services) = (scopes.clone(), services.clone());
        let answers_here = node.answers_here();
        async move {
            require_scope(&scopes, "orchestration:read")?;
            let services = services.ok_or_else(hand_back)?;
            services.require_settings_for(GIT_RESOLVE_PULL_REQUEST, &payload)?;
            let input = ResolvePullRequestInput::read(&payload).ok_or_else(gate)?;
            resolve_pull_request(&services.vcs, &services.providers, input, answers_here).await
        }
        .boxed()
    })
}

fn is_pull_request_method(tag: &str) -> bool {
    pull_request_live::METHODS
        .iter()
        .chain(&PULL_REQUEST_STREAMS)
        .any(|(method, _)| *method == tag)
}

/// Registered whatever the server can answer: without services every request goes back to Node.
pub(crate) fn with_pull_requests(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    live: Option<&Arc<PullRequestLive>>,
) -> Router {
    for (tag, scope) in pull_request_live::METHODS {
        let scopes = scopes.clone();
        let live = live.cloned();
        router = router.unary(tag, move |payload, _| match require_scope(&scopes, scope) {
            Ok(()) => pull_request_answer(live.clone(), tag, payload),
            Err(failure) => std::future::ready(Err(failure)).boxed(),
        });
    }
    for (tag, scope) in PULL_REQUEST_STREAMS {
        let scopes = scopes.clone();
        router = router.stream(tag, move |_, _| match require_scope(&scopes, scope) {
            Ok(()) => pull_request_live::refreshes::REFRESHES.subscribe(tag),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        });
    }
    router
}

fn pull_request_answer(
    live: Option<Arc<PullRequestLive>>,
    tag: &'static str,
    payload: Value,
) -> BoxFuture<'static, Result<Value, Failure>> {
    async move {
        let live = live.ok_or_else(hand_back)?;
        live.call(tag, payload).await
    }
    .boxed()
}

fn with_pull_request_thread(
    router: Router,
    scopes: &Arc<Vec<String>>,
    services: Option<&Arc<SourceControlServices>>,
    vcs: &Arc<VcsState>,
    git: Arc<Option<String>>,
) -> Router {
    let (scopes, services, vcs) = (scopes.clone(), services.cloned(), vcs.clone());
    router.unary(GIT_PREPARE_PULL_REQUEST_THREAD, move |payload, _| {
        let (scopes, services) = (scopes.clone(), services.clone());
        let (vcs, git) = (vcs.clone(), git.clone());
        async move {
            require_scope(&scopes, "source-control:write")?;
            let input = PreparePullRequestThreadInput::read(&payload).ok_or_else(gate)?;
            // A worktree prepared for a thread is attached to it.
            if !input.local && input.thread_id.is_some() {
                require_scope(&scopes, "orchestration:operate")?;
            }
            let services = services.ok_or_else(hand_back)?;
            services.require_settings_for(GIT_PREPARE_PULL_REQUEST_THREAD, &payload)?;
            let git = git
                .as_deref()
                .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
            let host = HostGit::new(git.to_owned(), Arc::clone(&services.definitions))
                .locked_by(Arc::clone(vcs.node()));
            let services = PreparePullRequestServices {
                vcs: Arc::clone(&services.vcs),
                providers: Arc::clone(&services.providers),
                definitions: Arc::clone(&services.definitions),
                git: Arc::new(host),
                inputs: Arc::new(NodePullRequestInputs { vcs }),
            };
            prepare_pull_request_thread(&services, input).await
        }
        .boxed()
    })
}

fn is_project_clone_method(tag: &str) -> bool {
    crate::project::project_clone_rpc::METHODS
        .iter()
        .any(|(method, _)| *method == tag)
}

/// Registered only while the clones are here, so that one tracker answers all of the methods.
pub(crate) fn with_project_clones(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    clones: Option<&Arc<SourceControlState>>,
) -> Router {
    use crate::project::project_clone_rpc::{METHODS, SUBSCRIBE, subscribe};

    let Some(clones) = clones else {
        return router;
    };
    for (tag, scope) in METHODS {
        let (scopes, clones) = (scopes.clone(), clones.clone());
        router = if tag == SUBSCRIBE {
            router.stream(tag, move |_, _| match require_scope(&scopes, scope) {
                Ok(()) => subscribe(&clones.clones),
                Err(failure) => futures::stream::once(async { Err(failure) }).boxed(),
            })
        } else {
            router.unary(tag, move |payload, _| match require_scope(&scopes, scope) {
                Ok(()) => project_clone_answer(clones.clone(), tag, payload),
                Err(failure) => std::future::ready(Err(failure)).boxed(),
            })
        };
    }
    router
}

fn project_clone_answer(
    state: Arc<SourceControlState>,
    tag: &'static str,
    payload: Value,
) -> BoxFuture<'static, Result<Value, Failure>> {
    async move {
        let hooks = Arc::new(state.clone_hooks.clone());
        source_control_rpc::clone_call(tag, payload, &state.rpc, &state.clones, hooks).await
    }
    .boxed()
}

/// Asked for `settings:write` as in `RpcAuthorization.ts`; a secret reference, which also needs
/// `providers:manage`, is not taken by `is_local`.
fn with_devices(mut router: Router, scopes: &Arc<Vec<String>>, state: &AppState) -> Router {
    use crate::device::device_service::rpc;
    use crate::device_eas_account::{DEVICE_EAS_ACCOUNT, eas_account};
    use crate::device_simlock_identity::{DEVICE_SIMLOCK_IDENTITY, identity};
    use crate::device_test_host::{DEVICE_TEST_HOST, test_host};

    let is_alone = state.vcs.node().answers_here();
    let (eas_scopes, eas_credentials) = (scopes.clone(), state.device_credentials.clone());
    router = router.unary(DEVICE_EAS_ACCOUNT, move |payload, _| {
        let (scopes, credentials) = (eas_scopes.clone(), eas_credentials.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            if is_alone {
                return rpc::check_sign_in(DEVICE_EAS_ACCOUNT, payload).await;
            }
            eas_account(&credentials, &payload).await
        }
        .boxed()
    });
    let (simlock_scopes, simlock_credentials) = (scopes.clone(), state.device_credentials.clone());
    router = router.unary(DEVICE_SIMLOCK_IDENTITY, move |payload, _| {
        let (scopes, credentials) = (simlock_scopes.clone(), simlock_credentials.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            if is_alone {
                return rpc::check_sign_in(DEVICE_SIMLOCK_IDENTITY, payload).await;
            }
            identity(&credentials, &payload).await
        }
        .boxed()
    });
    let (host_scopes, hosts) = (scopes.clone(), state.device_test_host.clone());
    router = router.unary(DEVICE_TEST_HOST, move |payload, _| {
        let (scopes, host) = (host_scopes.clone(), hosts.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            if is_alone {
                return rpc::test_host(payload).await;
            }
            test_host(&host, &payload).await
        }
        .boxed()
    });
    for (tag, scope) in rpc::UNARY {
        let (scopes, db) = (scopes.clone(), state.db.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, db) = (scopes.clone(), db.clone());
            async move {
                require_scope(&scopes, scope)?;
                if tag == rpc::DEVICE_LIST {
                    require_scope(&scopes, rpc::list_scope(&payload))?;
                }
                rpc::answer(tag, payload, db).await
            }
            .boxed()
        });
    }
    let state_scopes = scopes.clone();
    router.stream(rpc::SUBSCRIBE_DEVICE_STATE, move |_, _| {
        if let Err(failure) = require_scope(&state_scopes, "orchestration:read") {
            return futures::stream::once(async { Err(failure) }).boxed();
        }
        rpc::subscribe()
    })
}

fn with_secret_check(
    router: Router,
    scopes: &Arc<Vec<String>>,
    host: impl Fn() -> Option<Arc<secret_host::SecretHost>> + Send + Sync + 'static,
) -> Router {
    let scopes = scopes.clone();
    router.unary(secret_host::CHECK, move |payload, _| {
        let (scopes, host) = (scopes.clone(), host());
        async move {
            require_scope(&scopes, secret_host::CHECK_SCOPE)?;
            secret_host::check_for_client(host, &payload).await
        }
        .boxed()
    })
}

fn with_provider_update(router: Router, scopes: &Arc<Vec<String>>) -> Router {
    let scopes = scopes.clone();
    router.unary(server_update_provider::METHOD, move |payload, _| {
        let scopes = scopes.clone();
        async move {
            require_scope(&scopes, server_update_provider::SCOPE)?;
            server_update_provider::update_here(payload).await
        }
        .boxed()
    })
}

fn with_reset_credits(router: Router, scopes: &Arc<Vec<String>>) -> Router {
    let scopes = scopes.clone();
    router.unary(usage_limits::CONSUME_RESET_CREDIT, move |payload, _| {
        let scopes = scopes.clone();
        async move {
            require_scope(&scopes, usage_limits::CONSUME_SCOPE)?;
            if payload.get("sourceId").is_none() {
                return crate::provider_reset_credit::consume_here(&payload).await;
            }
            usage_limits::consume_here(&payload).await
        }
        .boxed()
    })
}

fn with_chat_gpt_handoff(
    router: Router,
    scopes: &Arc<Vec<String>>,
    node: &Arc<NodeCalls>,
) -> Router {
    let (scopes, node) = (scopes.clone(), node.clone());
    router.stream(
        PROVIDER_CHATGPT_HANDOFF_SUBSCRIBE,
        move |payload, _| match require_scope(&scopes, "providers:manage") {
            Ok(()) => {
                crate::provider_chatgpt_handoff_subscribe::subscribe(&payload, node.answers_here())
            }
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        },
    )
}

fn with_table_writes(mut router: Router, scopes: &Arc<Vec<String>>, state: &AppState) -> Router {
    for tag in [
        TASKS_CREATE,
        TASKS_UPDATE,
        TASKS_SET_STATUS,
        TASKS_CLAIM,
        TASKS_CONFIRM,
        TASKS_ASSIGN,
        TASKS_ADD_UPDATE,
        TASKS_DELETE,
    ] {
        let (scopes, tables) = (scopes.clone(), state.tables.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, tables) = (scopes.clone(), tables.clone());
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let write =
                    task_write(tag, &payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
                crate::task_service::write(&tables, Caller::Client, write).await
            }
            .boxed()
        });
    }
    for tag in [
        TEAM_WORKSPACE_SAVE,
        TEAM_WORKSPACE_CLAIM_REQUEST,
        TEAM_WORKSPACE_RELEASE_REQUEST,
        TEAM_WORKSPACE_MOVE_TEAM,
    ] {
        let (scopes, tables) = (scopes.clone(), state.tables.clone());
        let node = state.vcs.node().clone();
        router = router.unary(tag, move |payload, _| {
            let (scopes, tables, node) = (scopes.clone(), tables.clone(), node.clone());
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let write = workspace_write(tag, &payload)
                    .ok_or_else(|| hand_back_because(HandBack::Gate))?;
                crate::team_workspace_service::write(&tables, &node, Caller::Client, write).await
            }
            .boxed()
        });
    }
    router = with_scheduled_tasks(router, scopes);
    router = crate::workflows_rpc::routes(router, scopes);
    router = with_task_folder_additions(router, scopes, &state.vcs, &state.git, &state.tables);
    router = with_layout_approvals(router, scopes, &state.tables);
    router = with_storage_cleanup(router, scopes, &state.vcs, &state.tables);
    router = with_database_storage(router, scopes);
    with_triage(router, scopes, &state.vcs, &state.git)
}

/// Handed back until Node made `ortresd` maintain the database.
fn with_database_storage(router: Router, scopes: &Arc<Vec<String>>) -> Router {
    use crate::database_storage_host::{DATABASE_STORAGE, request_reclaim, status};
    let status_scopes = scopes.clone();
    let router = router.stream(SERVER_GET_DATABASE_STORAGE, move |_, _| {
        let allowed = require_scope(&status_scopes, "orchestration:read");
        match allowed.and_then(|()| DATABASE_STORAGE.get()) {
            Ok(storage) => status(&storage),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        }
    });
    let scopes = scopes.clone();
    router.unary(SERVER_RECLAIM_DATABASE_SPACE, move |_, _| {
        let scopes = scopes.clone();
        async move {
            require_scope(&scopes, "environment:maintain")?;
            request_reclaim(&DATABASE_STORAGE.get()?).await
        }
        .boxed()
    })
}

fn with_triage(
    router: Router,
    scopes: &Arc<Vec<String>>,
    vcs: &Arc<crate::vcs_branch::VcsState>,
    git: &Arc<Option<String>>,
) -> Router {
    let (scopes, node, git) = (scopes.clone(), vcs.node().clone(), git.clone());
    router.unary(SERVER_PREPARE_TRIAGE, move |payload, _| {
        let (scopes, node, git) = (scopes.clone(), node.clone(), git.clone());
        async move {
            require_scope(&scopes, "orchestration:operate")?;
            crate::server_prepare_triage::handler(&node, git.as_deref(), &payload).await
        }
        .boxed()
    })
}

fn with_storage_cleanup(
    router: Router,
    scopes: &Arc<Vec<String>>,
    vcs: &Arc<crate::vcs_branch::VcsState>,
    tables: &Arc<OwnedTables>,
) -> Router {
    let (report_scopes, report_tables) = (scopes.clone(), tables.clone());
    let router = router.stream(SERVER_GET_STORAGE_CLEANUP_REPORT, move |_, _| {
        let allowed = require_scope(&report_scopes, "orchestration:read");
        let tables = report_tables.clone();
        let checked = async move {
            allowed?;
            crate::storage_cleanup::live::ensure_ours(&tables, Caller::Client).await
        };
        stream::once(checked)
            .map(|checked| match checked {
                Ok(()) => crate::server_get_storage_cleanup_report::subscribe(),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            })
            .flatten()
            .boxed()
    });
    let (scopes, vcs, tables) = (scopes.clone(), vcs.clone(), tables.clone());
    router.unary(SERVER_RUN_STORAGE_CLEANUP, move |_, _| {
        let (scopes, vcs, tables) = (scopes.clone(), vcs.clone(), tables.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            crate::server_run_storage_cleanup::handler(&vcs, &tables).await
        }
        .boxed()
    })
}

/// The `scheduledTasks.*` changes and list. Until Node made `ortresd` their writer, they are
/// handed back.
pub(crate) fn with_scheduled_tasks(mut router: Router, scopes: &Arc<Vec<String>>) -> Router {
    fn hosted() -> Result<Hosted, Failure> {
        SCHEDULED_TASKS
            .get()
            .ok_or_else(|| hand_back_because(HandBack::Db))
    }
    let subscribe_scopes = scopes.clone();
    router = router.stream(SCHEDULED_TASKS_SUBSCRIBE, move |_, _| {
        let hosted = require_scope(&subscribe_scopes, "orchestration:read").and_then(|()| hosted());
        let can_operate = require_scope(&subscribe_scopes, "orchestration:operate").is_ok();
        match hosted {
            Ok(hosted) => scheduled::subscribe(&hosted.service, can_operate)
                .map(|list| list.map(|list| vec![list]))
                .boxed(),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        }
    });
    for tag in [
        SCHEDULED_TASKS_UPSERT,
        SCHEDULED_TASKS_SET_ENABLED,
        SCHEDULED_TASKS_DELETE,
        SCHEDULED_TASKS_RUN_NOW,
        SCHEDULED_TASKS_ROTATE_WEBHOOK_TOKEN,
    ] {
        let scopes = scopes.clone();
        router = router.unary(tag, move |payload, _| {
            let scopes = scopes.clone();
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                let hosted = hosted()?;
                if tag == SCHEDULED_TASKS_UPSERT {
                    let input = scheduled::read_upsert(&payload).ok_or_else(gate)?;
                    return hosted
                        .run(async move |service| scheduled::upsert(&service, input).await)
                        .await?;
                }
                if tag == SCHEDULED_TASKS_SET_ENABLED {
                    let (id, enabled) = scheduled::read_set_enabled(&payload).ok_or_else(gate)?;
                    return hosted
                        .run(async move |service| {
                            scheduled::set_enabled(&service, id, enabled).await
                        })
                        .await?;
                }
                let id = scheduled::read_id(&payload).ok_or_else(gate)?;
                hosted
                    .run(async move |service| match tag {
                        SCHEDULED_TASKS_DELETE => scheduled::delete(&service, id).await,
                        SCHEDULED_TASKS_RUN_NOW => scheduled::run_now(&service, id).await,
                        _ => scheduled::rotate_webhook_token(&service, id).await,
                    })
                    .await?
            }
            .boxed()
        });
    }
    router
}

fn with_task_folder_additions(
    router: Router,
    scopes: &Arc<Vec<String>>,
    vcs: &Arc<crate::vcs_branch::VcsState>,
    git: &Arc<Option<String>>,
    tables: &Arc<OwnedTables>,
) -> Router {
    let (scopes, vcs) = (scopes.clone(), vcs.clone());
    let (git, tables) = (git.clone(), tables.clone());
    router.unary(WORKSPACE_ADD_TASK_FOLDER_REPOSITORY, move |payload, _| {
        let (scopes, vcs) = (scopes.clone(), vcs.clone());
        let (git, tables) = (git.clone(), tables.clone());
        async move {
            require_scope(&scopes, "source-control:write")?;
            let git = git
                .as_deref()
                .ok_or_else(|| hand_back_because(HandBack::NoGit))?;
            let input = AddRepository::read(&payload).ok_or_else(gate)?;
            let task_folders = LiveTaskFolders::open(&vcs, &tables, git).await?;
            task_folders.add(input).await
        }
        .boxed()
    })
}

fn with_layout_approvals(
    router: Router,
    scopes: &Arc<Vec<String>>,
    tables: &Arc<OwnedTables>,
) -> Router {
    let (scopes, tables) = (scopes.clone(), tables.clone());
    router.unary(WORKSPACE_APPROVE_LAYOUT_COMMANDS, move |payload, _| {
        let (scopes, tables) = (scopes.clone(), tables.clone());
        async move {
            require_scope(&scopes, "terminal:operate")?;
            let input = ApproveLayoutCommandsInput::read(&payload).ok_or_else(gate)?;
            approve_layout_commands(&tables, input).await
        }
        .boxed()
    })
}

/// Content search, the review preview, the ACP registry and the agent assets.
fn with_environment_tools(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    state: &AppState,
) -> Router {
    let search_scopes = scopes.clone();
    let (git, files, indexes) = (
        state.git.clone(),
        state.files.clone(),
        state.content_indexes.clone(),
    );
    router = router.unary(SEARCH_CONTENTS, move |payload, _| {
        let (scopes, git) = (search_scopes.clone(), git.clone());
        let (files, indexes) = (files.clone(), indexes.clone());
        async move {
            require_scope(&scopes, "filesystem:read")?;
            let Some(git) = git.as_deref() else {
                return Err(hand_back_because(HandBack::NoGit));
            };
            let input = crate::file_search::contents::parse_input(&payload).ok_or_else(gate)?;
            let found =
                crate::file_search::contents::search(&indexes, git, &files.home, &input).await;
            match found
                .as_ref()
                .and_then(crate::file_search::contents::to_json)
            {
                Some(found) => Ok(found),
                None => Err(unlisted(Listing::Contents, payload, files).await),
            }
        }
        .boxed()
    });
    let preview_scopes = scopes.clone();
    let git = state.git.clone();
    let bounds = ClientBounds::of(state);
    let write_bounds = bounds.clone();
    let (vcs, previews) = (state.vcs.clone(), state.diff_previews.clone());
    router = router.unary(GET_DIFF_PREVIEW, move |payload, _| {
        let (scopes, git, bounds) = (preview_scopes.clone(), git.clone(), bounds.clone());
        let (vcs, previews) = (vcs.clone(), previews.clone());
        async move {
            require_scope(&scopes, "filesystem:read")?;
            let Some(git) = git.as_deref() else {
                return Err(hand_back_because(HandBack::NoGit));
            };
            let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
            bounds.review(DIFF_PREVIEW, &cwd).await?;
            crate::vcs_status::review_diff_preview::answer(
                git,
                vcs.status_caches(),
                &previews,
                &payload,
            )
            .await
            .ok_or_else(|| bounds.unread(DIFF_PREVIEW, &cwd))
        }
        .boxed()
    });
    let (scan_scopes, scan_files) = (scopes.clone(), state.files.clone());
    router = router.unary(WORKSPACE_SCAN_FOLDERS, move |payload, _| {
        let (scopes, files) = (scan_scopes.clone(), scan_files.clone());
        async move {
            require_scope(&scopes, "filesystem:read")?;
            if ortres_fs::collation::alone() {
                let read = move || {
                    let root = payload["workspaceRoot"].as_str().unwrap_or_default();
                    folder_answers::scan(root, &files.home)
                };
                return read_alone(read).await;
            }
            match tokio::task::spawn_blocking(move || {
                crate::workspace_scan_folders::answer(&payload, &files.home)
            })
            .await
            {
                Ok(Some(answer)) => answer.map_err(Failure::Fail),
                Ok(None) => Err(unsupported()),
                Err(join) => Err(Failure::Die(json!(join.to_string()))),
            }
        }
        .boxed()
    });
    let write_scopes = scopes.clone();
    let write_vcs = state.vcs.clone();
    router = router.unary(PROJECTS_WRITE_FILE, move |payload, _| {
        let (scopes, bounds) = (write_scopes.clone(), write_bounds.clone());
        let vcs = write_vcs.clone();
        async move {
            require_scope(&scopes, "filesystem:write")?;
            let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
            bounds.write(&payload).await?;
            let written = tokio::task::spawn_blocking(move || {
                crate::projects_write_file::write(&payload)
                    .map_err(|failure| bounds.unwritten(&payload, failure))
            })
            .await
            .map_err(|join| Failure::Die(json!(join.to_string())))??;
            if written.created {
                crate::projects_write_file::refresh_entries(vcs.node(), &cwd).await;
            }
            Ok(json!({ "relativePath": written.relative_path }))
        }
        .boxed()
    });
    router = thread_search_routes(router, scopes, state);
    router = project_folder_routes(router, scopes, state);
    router = guest_share_routes(router, scopes, state);
    router = crate::acp_registry_management::routes(router, scopes, &state.db, state.vcs.node());
    let registry_scopes = scopes.clone();
    let (registry, vcs) = (state.acp_registry.clone(), state.vcs.clone());
    router = router.unary(SEARCH_ACP_REGISTRY, move |payload, _| {
        let (scopes, registry) = (registry_scopes.clone(), registry.clone());
        let vcs = vcs.clone();
        async move {
            require_scope(&scopes, "orchestration:read")?;
            registry.search(vcs.node(), &payload).await
        }
        .boxed()
    });
    let generator_scopes = scopes.clone();
    let (settings, files) = (state.settings.clone(), state.files.clone());
    let is_alone = state.vcs.node().answers_here();
    router = router.unary(LIST_TEXT_GENERATOR_MODELS, move |payload, _| {
        let scopes = generator_scopes.clone();
        let (settings, files) = (settings.clone(), files.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            let service = crate::server_list_text_generator_models::service(
                &settings.path,
                &files.server.secrets_dir,
                settings.managed_policy,
                is_alone,
            );
            service.handle(&payload).await
        }
        .boxed()
    });
    let reconnect_scopes = scopes.clone();
    let (settings, files) = (state.settings.clone(), state.files.clone());
    router = router.unary(PROVIDER_CHATGPT_RECONNECT_PROFILE, move |payload, _| {
        let scopes = reconnect_scopes.clone();
        let (settings, files) = (settings.clone(), files.clone());
        async move {
            require_scope(&scopes, "providers:manage")?;
            crate::provider_chatgpt_reconnect_profile::answer(
                payload,
                settings.path.clone(),
                files.server.secrets_dir.clone(),
                settings.managed_policy,
            )
            .await
        }
        .boxed()
    });
    router = provider_install_routes(router, scopes.clone(), state.settings.managed_policy);
    let prepare_scopes = scopes.clone();
    let (registry, vcs) = (state.acp_registry.clone(), state.vcs.clone());
    let prepare_managed_policy = state.settings.managed_policy;
    router = router.unary(PREPARE_ACP_AGENT, move |payload, _| {
        let (scopes, registry) = (prepare_scopes.clone(), registry.clone());
        let vcs = vcs.clone();
        async move {
            require_scope(&scopes, "providers:manage")?;
            // An administrator's policy may forbid the driver; Node words that.
            if prepare_managed_policy {
                return Err(hand_back_because(HandBack::Unsupported));
            }
            registry.prepare(vcs.node(), &payload).await
        }
        .boxed()
    });
    let harness_scopes = scopes.clone();
    router = router.unary(DISCOVER_HARNESSES, move |payload, _| {
        let scopes = harness_scopes.clone();
        async move {
            require_scope(&scopes, "providers:manage")?;
            harness_discovery::discover(&payload).await
        }
        .boxed()
    });
    let (discovery_scopes, discovery_settings) = (scopes.clone(), state.settings.clone());
    let is_alone = state.vcs.node().answers_here();
    router = router.unary(DISCOVER_INFERENCE_SERVERS, move |payload, _| {
        let (scopes, settings) = (discovery_scopes.clone(), discovery_settings.clone());
        async move {
            require_scope(&scopes, "settings:write")?;
            discovery::discover(settings, &payload, is_alone).await
        }
        .boxed()
    });
    let activity_scopes = scopes.clone();
    // Its leases end with this router, so when the connection closes.
    let activity = state.background.connection();
    router = router.unary(REPORT_CLIENT_ACTIVITY, move |payload, _| {
        let answer = require_scope(&activity_scopes, "orchestration:read")
            .and_then(|()| activity.report(&payload));
        futures::future::ready(answer).boxed()
    });
    let resource_scopes = scopes.clone();
    router = crate::resource_monitor::resource_monitor::methods::routes(
        router,
        Arc::new(move |scope| require_scope(&resource_scopes, scope)),
    );
    router =
        crate::server_keybindings::routes(router, scopes, state.vcs.node(), &state.settings.path);
    let server_scopes = scopes.clone();
    router = crate::server_methods::routes(
        router,
        Arc::new(move |scope| require_scope(&server_scopes, scope)),
        &state.server_methods,
    );
    let uninstall_scopes = scopes.clone();
    let (registry, vcs) = (state.acp_registry.clone(), state.vcs.clone());
    router = router.unary(UNINSTALL_ACP_BINARY, move |payload, _| {
        let (scopes, registry) = (uninstall_scopes.clone(), registry.clone());
        let vcs = vcs.clone();
        async move {
            require_scope(&scopes, "providers:manage")?;
            registry.uninstall(vcs.node(), &payload).await
        }
        .boxed()
    });
    let host = crate::agent_assets::rpc::AgentAssetsHost {
        home: state.files.home.clone(),
        library_dir: state.marketplace.library_dir.clone(),
        db: state.db.clone(),
        node: Some(state.vcs.node().clone()),
    };
    for tag in [
        LIST_AGENT_ASSETS,
        INSTALL_AGENT_SKILL,
        REMOVE_AGENT_SKILL,
        UPDATE_AGENT_SKILL,
        REMOVE_AGENT_MCP_SERVER,
        SET_AGENT_MCP_SERVER_ENABLED,
    ] {
        let (scopes, host) = (scopes.clone(), host.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, host) = (scopes.clone(), host.clone());
            async move {
                let scope = if tag == LIST_AGENT_ASSETS {
                    "orchestration:read"
                } else {
                    "orchestration:operate"
                };
                require_scope(&scopes, scope)?;
                crate::agent_assets::rpc::answer(tag, &host, payload).await
            }
            .boxed()
        });
    }
    let stop_scopes = scopes.clone();
    let list_scopes = scopes.clone();
    router = router
        .unary(preview_ports::STOP_LOCAL_SERVER, move |payload, _| {
            let scopes = stop_scopes.clone();
            async move {
                require_scope(&scopes, preview_ports::STOP_LOCAL_SERVER_SCOPE)?;
                preview_ports::stop_local_server(payload).await
            }
            .boxed()
        })
        .stream(
            preview_ports::SUBSCRIBE_LOCAL_SERVERS,
            move |payload, _| match require_scope(
                &list_scopes,
                preview_ports::SUBSCRIBE_LOCAL_SERVERS_SCOPE,
            ) {
                Ok(()) => preview_ports::subscribe_local_servers(&payload),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            },
        );
    for (tag, scope) in crate::inference::local_engine_manager::rpc::UNARY {
        let scopes = scopes.clone();
        router = router.unary(tag, move |payload, _| {
            let scopes = scopes.clone();
            async move {
                require_scope(&scopes, scope)?;
                crate::inference::local_engine_manager::rpc::answer_here(tag, &payload).await
            }
            .boxed()
        });
    }
    for (tag, scope) in inference_host::UNARY {
        let scopes = scopes.clone();
        router = router.unary(tag, move |payload, _| {
            let scopes = scopes.clone();
            async move {
                require_scope(&scopes, scope)?;
                inference_host::answer_here(tag, &payload).await
            }
            .boxed()
        });
    }
    router = with_secret_check(router, scopes, || secret_host::SECRETS.get().cloned());
    router = with_reset_credits(router, scopes);
    router = with_provider_update(router, scopes);
    let marketplace = state.marketplace_manager.clone();
    for tag in crate::marketplace::manager::rpc::UNARY {
        let (scopes, marketplace) = (scopes.clone(), marketplace.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, marketplace) = (scopes.clone(), marketplace.clone());
            async move {
                require_scope(&scopes, "orchestration:operate")?;
                crate::marketplace::manager::rpc::answer(tag, &marketplace, &payload).await
            }
            .boxed()
        });
    }
    for tag in crate::agent_profiles::agent_profile_service::rpc::UNARY {
        let (scopes, profiles) = (scopes.clone(), state.agent_profiles.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, profiles) = (scopes.clone(), profiles.clone());
            async move {
                require_scope(&scopes, "providers:manage")?;
                // The scope just checked is the one that lets a session read instructions.
                crate::agent_profiles::agent_profile_service::rpc::answer(
                    tag, &profiles, &payload, true,
                )
                .await
            }
            .boxed()
        });
    }
    let router = crate::agent_profiles::agent_profile_service::rpc::mount_subscription(
        router,
        scopes,
        &state.agent_profiles,
    );
    let scopes = scopes.clone();
    router.stream(MARKETPLACE_SUBSCRIBE, move |_, _| {
        if let Err(failure) = require_scope(&scopes, "orchestration:read") {
            return futures::stream::once(async { Err(failure) }).boxed();
        }
        marketplace
            .stream_changes()
            .map(|snapshot| {
                snapshot
                    .map(|snapshot| vec![snapshot])
                    .map_err(Failure::from)
            })
            .boxed()
    })
}

/// `rpcAuthorizationError` in apps/server/src/auth/RpcAuthorization.ts.
fn thread_search_routes(router: Router, scopes: &Arc<Vec<String>>, state: &AppState) -> Router {
    let (held, search, db) = (
        scopes.clone(),
        state.thread_search.clone(),
        state.db.clone(),
    );
    let router = router.unary(SEARCH_THREAD, move |payload, _| {
        let (scopes, search, db) = (held.clone(), search.clone(), db.clone());
        async move {
            require_scope(&scopes, "orchestration:read")?;
            let input = crate::orchestration_thread_search::read_search_thread(&payload)
                .ok_or_else(gate)?;
            let searches = search.over(db);
            crate::orchestration_thread_search::search_thread(&searches, input).await
        }
        .boxed()
    });
    let (held, search, db) = (
        scopes.clone(),
        state.thread_search.clone(),
        state.db.clone(),
    );
    router.stream(SEARCH_THREAD_STREAM, move |payload, _| {
        let failed = |failure| futures::stream::once(async { Err(failure) }).boxed();
        if let Err(failure) = require_scope(&held, "orchestration:read") {
            return failed(failure);
        }
        let Some(input) = crate::orchestration_thread_search::read_search_thread(&payload) else {
            return failed(gate());
        };
        let searches = Arc::new(search.over(db.clone()));
        crate::orchestration_thread_search::search_thread_stream(searches, input)
    })
}

/// What a project method brings to `node_projects`.
fn project_sources(state: &AppState) -> impl Fn() -> node_projects::Sources + use<> {
    let (vcs, db, git) = (state.vcs.clone(), state.db.clone(), state.git.clone());
    let state_dir = state.files.server.state_dir.clone();
    let registry = Arc::new(crate::vcs_driver_registry::layer());
    move || node_projects::Sources {
        node: vcs.node().clone(),
        db: db.clone(),
        vcs: registry.clone(),
        git: git.clone(),
        state_dir: state_dir.to_string_lossy().into_owned(),
    }
}

fn project_folder_routes(router: Router, scopes: &Arc<Vec<String>>, state: &AppState) -> Router {
    let sources = Arc::new(project_sources(state));
    let (held, host, from) = (
        scopes.clone(),
        state.project_folders.clone(),
        sources.clone(),
    );
    let router = router.unary(PROJECTS_ENSURE_SCRATCH, move |_, _| {
        let (scopes, host, sources) = (held.clone(), host.clone(), from());
        async move {
            require_scope(&scopes, "orchestration:operate")?;
            node_projects::ensure_scratch(&host, sources).await
        }
        .boxed()
    });
    let (held, host, from) = (
        scopes.clone(),
        state.project_folders.clone(),
        sources.clone(),
    );
    let router = router.unary(PROJECTS_CREATE_NEW, move |payload, _| {
        let (scopes, host, sources) = (held.clone(), host.clone(), from());
        async move {
            require_scope(&scopes, "orchestration:operate")?;
            let name = crate::project::managed_project_folders::rpc::read_name(&payload);
            node_projects::create_new(&host, sources, name.ok_or_else(gate)?).await
        }
        .boxed()
    });
    let (held, host, from) = (scopes.clone(), state.project_folders.clone(), sources);
    router.unary(PROJECTS_CREATE_FROM_THREAD, move |payload, _| {
        let (scopes, host, sources) = (held.clone(), host.clone(), from());
        async move {
            require_scope(&scopes, "orchestration:operate")?;
            let thread_id =
                crate::project::scratch_thread_promotion_rpc::read_create_from_thread(&payload);
            node_projects::create_from_thread(&host, sources, thread_id.ok_or_else(gate)?).await
        }
        .boxed()
    })
}

fn guest_share_routes(router: Router, scopes: &Arc<Vec<String>>, state: &AppState) -> Router {
    let (scopes, vcs, db) = (scopes.clone(), state.vcs.clone(), state.db.clone());
    let secrets_dir = state.files.server.secrets_dir.clone();
    let read_settings = crate::source_control::source_control_services::settings_file(
        state.settings.path.clone(),
        state.settings.managed_policy,
    );
    router.unary(GUEST_SHARE_CREATE, move |payload, _| {
        let scopes = scopes.clone();
        let sources = crate::node_guest_shares::Sources {
            node: vcs.node().clone(),
            db: db.clone(),
            read_settings: read_settings.clone(),
            secrets_dir: secrets_dir.clone(),
        };
        async move {
            for scope in crate::guest_share_rpc::REQUIRED_SCOPES {
                require_scope(&scopes, scope)?;
            }
            let thread_id = crate::guest_share_rpc::read_create(&payload);
            crate::node_guest_shares::create(sources, thread_id.ok_or_else(gate)?).await
        }
        .boxed()
    })
}

pub(crate) fn require_scope(scopes: &[String], scope: &str) -> Result<(), Failure> {
    if scopes.iter().any(|granted| granted == scope) {
        return Ok(());
    }
    Err(missing_scope(scope))
}

/// `rpcAuthorizationError`.
pub(crate) fn missing_scope(scope: &str) -> Failure {
    Failure::Fail(json!({
        "_tag": "EnvironmentAuthorizationError",
        "message": format!("The authenticated token is missing required scope: {scope}."),
        "requiredScope": legacy_parent(scope),
        "requiredPermission": scope,
    }))
}

/// `ProviderSetupError` in packages/contracts/src/providerSetup.ts.
/// `provider.install.*`. Without installs of its own, under a managed policy, ortresd hands
/// them to Node, which then owns them.
fn provider_install_routes(
    mut router: Router,
    scopes: Arc<Vec<String>>,
    managed_policy: bool,
) -> Router {
    let host = move || {
        provider_install::host()
            .filter(|_| !managed_policy)
            .ok_or_else(|| hand_back_because(HandBack::Unsupported))
    };
    for tag in [
        provider_install::START,
        provider_install::CANCEL,
        provider_install::REMOVE,
    ] {
        let scopes = scopes.clone();
        router = router.unary(tag, move |payload, _| {
            let scopes = scopes.clone();
            async move {
                require_scope(&scopes, "providers:manage")?;
                let host = host()?;
                let invalid = || hand_back_because(HandBack::Unsupported);
                if tag == provider_install::CANCEL {
                    let input = provider_installation_rpc::read_cancel(&payload);
                    let input = input.ok_or_else(invalid)?;
                    return provider_installation_rpc::cancel(&host, input).await;
                }
                let instance_id = read_instance(&payload).ok_or_else(invalid)?;
                if tag == provider_install::START {
                    provider_installation_rpc::start(&host, instance_id).await
                } else {
                    provider_installation_rpc::remove(&host, instance_id).await
                }
            }
            .boxed()
        });
    }
    router.stream(provider_install::SUBSCRIBE, move |payload, _| {
        let watched = require_scope(&scopes, "orchestration:read").and_then(|()| {
            let invalid = || hand_back_because(HandBack::Unsupported);
            let instance_id = read_instance(&payload).ok_or_else(invalid)?;
            Ok(provider_installation_rpc::subscribe(&host()?, &instance_id))
        });
        watched.unwrap_or_else(|failure| stream::once(async { Err(failure) }).boxed())
    })
}

pub(crate) fn setup_failure(error: &ProviderSetupError) -> Failure {
    let mut failure = json!({
        "_tag": "ProviderSetupError",
        "instanceId": error.instance_id,
        "operation": error.operation,
        "detail": error.detail,
    });
    if let Some(cause) = &error.cause {
        failure["cause"] = (**cause).clone();
    }
    Failure::Fail(failure)
}

/// `authScopeRequiredResponse` in packages/contracts/src/auth.ts, so older
/// clients can still decode the scope.
fn legacy_parent(scope: &str) -> &str {
    match scope {
        "filesystem:read" | "diagnostics:read" => "orchestration:read",
        "settings:write"
        | "providers:manage"
        | "environment:maintain"
        | "preview:operate"
        | "source-control:write"
        | "filesystem:write" => "orchestration:operate",
        "terminal:read" => "terminal:operate",
        "relay:configure" => "relay:write",
        other => other,
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn takes_marketplace_and_agent_profile_requests_it_reads_as_node_does() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(MARKETPLACE_SUBSCRIBE, json!({})),
            &session
        ));
        assert!(!is_local(
            &request(MARKETPLACE_SUBSCRIBE, json!([])),
            &session
        ));
        assert!(may_hand_back(MARKETPLACE_SUBSCRIBE));
        assert!(is_local(
            &request(AGENT_PROFILES_SUBSCRIBE, json!({})),
            &session
        ));
        assert!(!is_local(
            &request(AGENT_PROFILES_SUBSCRIBE, json!([])),
            &session
        ));
        assert!(may_hand_back(AGENT_PROFILES_SUBSCRIBE));
        let commit = json!({
            "actionId": "a", "cwd": env!("CARGO_MANIFEST_DIR"), "action": "commit",
            "commitMessage": "Message",
        });
        assert!(is_local(
            &request(GIT_RUN_STACKED_ACTION, commit.clone()),
            &session
        ));
        let mut push = commit;
        push["action"] = json!("commit_push");
        assert!(is_local(
            &request(GIT_RUN_STACKED_ACTION, push.clone()),
            &session
        ));
        // A model writes the message.
        push["commitMessage"] = Value::Null;
        assert!(!is_local(&request(GIT_RUN_STACKED_ACTION, push), &session));
        assert!(may_hand_back(GIT_RUN_STACKED_ACTION));
        let valid = json!({
            "itemId": "mcp:memory", "scope": "global", "projectIds": [], "agentIds": [],
            "configuration": [], "credentials": [], "enabled": true, "toolName": "t",
            "id": "reviewer", "name": "Reviewer", "instructions": "Review.",
            "expectedRevision": "r", "archived": true,
        });
        let marketplace = crate::marketplace::manager::rpc::UNARY;
        let profiles = crate::agent_profiles::agent_profile_service::rpc::UNARY;
        for tag in marketplace.into_iter().chain(profiles) {
            assert!(is_local(&request(tag, valid.clone()), &session), "{tag}");
            assert!(!is_local(&request(tag, json!({})), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
    }

    #[test]
    fn takes_pull_request_lookups_and_layout_approvals_node_would_decode() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let approvals =
            json!([{ "kind": "create", "command": "true" }, { "kind": "remove", "command": null }]);
        for (tag, valid, refused) in [
            (
                GIT_RESOLVE_PULL_REQUEST,
                json!({ "cwd": "/repo", "reference": "#42" }),
                json!({ "cwd": "/repo", "reference": " " }),
            ),
            (
                WORKSPACE_APPROVE_LAYOUT_COMMANDS,
                json!({ "projectId": "p", "approvals": approvals }),
                json!({ "projectId": "p", "approvals": [{ "kind": "create" }] }),
            ),
            (VCS_PULL, json!({ "cwd": " /repo " }), json!({ "cwd": " " })),
        ] {
            assert!(is_local(&request(tag, valid), &session), "{tag}");
            assert!(!is_local(&request(tag, refused), &session), "{tag}");
            assert!(!is_local(&request(tag, json!({})), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
    }

    /// An approval lets the server run that text, so a session that may only read or steer agents
    /// cannot give one.
    #[tokio::test]
    async fn approving_layout_commands_needs_the_scope_that_runs_terminals() {
        let answer = |scopes: &[&str]| {
            let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
            let router = with_layout_approvals(Router::new(), &scopes, &Arc::default());
            async move {
                let mut session = Session::new(Arc::new(router), Vec::new());
                session.handle_value(&json!({
                    "_tag": "Request", "id": "1", "tag": WORKSPACE_APPROVE_LAYOUT_COMMANDS,
                    "headers": [], "payload": { "projectId": "p", "approvals": [] },
                }));
                session.next().await.encode()
            }
        };
        let refused = answer(&["orchestration:operate", "filesystem:read"]).await;
        let error = &refused["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{refused}");
        assert_eq!(error["requiredPermission"], "terminal:operate");
        // No database is open yet, so Node still answers.
        let handed_back = answer(&["terminal:operate"]).await;
        assert_eq!(handed_back["exit"]["cause"][0]["defect"]["_tag"], DEFER_TAG);
    }

    #[tokio::test]
    async fn adding_to_a_task_folder_needs_the_scope_that_writes_to_git() {
        let answer = |scopes: &[&str]| {
            let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
            let (vcs, git, tables) = (Arc::default(), Arc::default(), Arc::default());
            let router = with_task_folder_additions(Router::new(), &scopes, &vcs, &git, &tables);
            async move {
                let mut session = Session::new(Arc::new(router), Vec::new());
                session.handle_value(&json!({
                    "_tag": "Request", "id": "1", "tag": WORKSPACE_ADD_TASK_FOLDER_REPOSITORY,
                    "headers": [], "payload": { "threadId": "t", "repositoryPath": "/repo" },
                }));
                session.next().await.encode()
            }
        };
        let refused = answer(&["orchestration:operate", "source-control:read"]).await;
        let error = &refused["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{refused}");
        assert_eq!(error["requiredPermission"], "source-control:write");
        // No Git was found, so Node still answers.
        let handed_back = answer(&["source-control:write"]).await;
        assert_eq!(handed_back["exit"]["cause"][0]["defect"]["_tag"], DEFER_TAG);
    }

    #[tokio::test]
    async fn database_storage_and_triage_need_node_s_scopes() {
        let answer = |tag: &'static str, scope: &str| {
            let scopes = Arc::new(vec![scope.to_owned()]);
            let router = with_database_storage(Router::new(), &scopes);
            let router = with_triage(router, &scopes, &Arc::default(), &Arc::default());
            async move {
                let mut session = Session::new(Arc::new(router), Vec::new());
                session.handle_value(&json!({
                    "_tag": "Request", "id": "1", "tag": tag, "headers": [],
                    "payload": { "client": {} },
                }));
                session.next().await.encode()
            }
        };
        for tag in [
            SERVER_GET_DATABASE_STORAGE,
            SERVER_RECLAIM_DATABASE_SPACE,
            SERVER_PREPARE_TRIAGE,
        ] {
            let scopes = crate::rpc_scopes::RPC_REQUIRED_SCOPES;
            let Some((_, scope)) = scopes.iter().find(|(method, _)| *method == tag) else {
                panic!("no scope for {tag}");
            };
            let refused = answer(tag, "terminal:operate").await;
            let error = &refused["exit"]["cause"][0]["error"];
            assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{refused}");
            assert_eq!(error["requiredPermission"], *scope, "{tag}");
            // Nothing was handed over yet, so Node still answers.
            let handed_back = answer(tag, scope).await;
            let defect = &handed_back["exit"]["cause"][0]["defect"];
            assert_eq!(defect["_tag"], DEFER_TAG, "{handed_back}");
        }
    }

    #[tokio::test]
    async fn a_chat_gpt_handoff_needs_the_scope_that_manages_providers() {
        let scopes = Arc::new(vec!["orchestration:operate".to_owned()]);
        let router = with_chat_gpt_handoff(Router::new(), &scopes, &Arc::default());
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": PROVIDER_CHATGPT_HANDOFF_SUBSCRIBE, "headers": [],
            "payload": {
                "instanceId": "codex", "environmentId": "environment", "attemptId": "",
                "returnUrl": "", "profile": null,
            },
        }));
        let reply = session.next().await.encode();
        let error = &reply["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{reply}");
        assert_eq!(error["requiredPermission"], "providers:manage");
    }

    /// The permission a session of `scopes` lacks for this request.
    async fn lacks(router: Router, tag: &str, payload: Value) -> Value {
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": tag, "headers": [], "payload": payload,
        }));
        let reply = session.next().await.encode();
        let error = &reply["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{reply}");
        error["requiredPermission"].clone()
    }

    #[tokio::test]
    async fn checking_a_secret_without_the_scope_runs_no_secret_provider() {
        let node = crate::project::project_clone_node::test_node::start(|tag, _| {
            panic!("Node was asked for {tag}")
        });
        let (host, reads) = secret_host::test_support::counting(&node);
        let host = move || Some(Arc::clone(&host));
        let payload = json!({ "source": { "provider": "vault", "reference": "op://a/b/c" } });
        let scopes = Arc::new(vec!["orchestration:operate".to_owned()]);
        let router = with_secret_check(Router::new(), &scopes, host.clone());
        let lacking = lacks(router, secret_host::CHECK, payload.clone()).await;
        assert_eq!(lacking, secret_host::CHECK_SCOPE);
        assert_eq!(reads(), 0);

        // With the scope the same request does run it, so the count above means something.
        let scopes = Arc::new(vec![secret_host::CHECK_SCOPE.to_owned()]);
        let router = Arc::new(with_secret_check(Router::new(), &scopes, host));
        let mut session = Session::new(router, Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": secret_host::CHECK, "headers": [],
            "payload": payload,
        }));
        session.next().await;
        assert_eq!(reads(), 1);
    }

    #[tokio::test]
    async fn answers_reset_credits_of_a_source_or_an_instance() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let tag = usage_limits::CONSUME_RESET_CREDIT;
        let takes = |payload: &Value| {
            let request = json!({
                "_tag": "Request", "id": "1", "tag": tag, "headers": [], "payload": payload,
            });
            is_local(&request, &session)
        };
        let source = json!({ "sourceId": "hub", "accountId": "a.json", "creditId": "c" });
        assert!(takes(&source));
        assert!(takes(&json!({ "instanceId": "codex" })));
        assert!(takes(&json!({ "instanceId": "codex", "creditId": "c" })));
        for payload in [
            json!({ "instanceId": "codex", "creditId": " " }),
            json!({ "instanceId": "codex", "sourceId": "hub", "accountId": "a", "creditId": "c" }),
            json!({ "sourceId": "hub", "accountId": "a.json" }),
            json!({ "sourceId": "hub", "accountId": " ", "creditId": "c" }),
            json!({ "sourceId": 1, "accountId": "a", "creditId": "c" }),
        ] {
            assert!(!takes(&payload), "{payload}");
        }
        assert!(may_hand_back(tag));
        let scope = usage_limits::CONSUME_SCOPE;
        assert_eq!(crate::rpc_scopes::required_scope(tag), Some(scope));
        let scopes = Arc::new(vec!["orchestration:operate".to_owned()]);
        let router = with_reset_credits(Router::new(), &scopes);
        assert_eq!(lacks(router, tag, source).await, scope);
    }

    #[test]
    fn takes_only_preview_requests_the_contract_takes() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        for (tag, valid, refused) in [
            (
                preview_ports::STOP_LOCAL_SERVER,
                json!({ "pid": 12, "port": 3000 }),
                json!({ "pid": 0, "port": 3000 }),
            ),
            (
                preview_ports::SUBSCRIBE_LOCAL_SERVERS,
                json!({ "configuredUrls": ["http://localhost:3000/"] }),
                json!({ "configuredUrls": [""] }),
            ),
            (
                "preview.list",
                json!({ "threadId": "thread-1" }),
                json!({ "threadId": " " }),
            ),
            ("subscribePreviewEvents", json!({}), json!([])),
        ] {
            assert!(is_local(&request(tag, valid), &session), "{tag}");
            assert!(!is_local(&request(tag, refused), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
    }

    #[test]
    fn answers_every_local_engine_request_node_would_and_never_hands_one_back() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let valid = json!({ "kind": "ollama", "action": "stop", "launchConfig": {} });
        let model = json!({ "kind": "ollama", "action": "load", "model": "m" });
        for (tag, _) in crate::inference::local_engine_manager::rpc::UNARY {
            let valid = if tag == "localEngines.manageModel" {
                &model
            } else {
                &valid
            };
            assert!(is_local(&request(tag, valid.clone()), &session), "{tag}");
            assert!(!is_local(&request(tag, json!([])), &session), "{tag}");
            assert!(!may_hand_back(tag), "{tag}");
        }
        let logs = json!({ "kind": "ollama", "limit": -1 });
        assert!(!is_local(&request("localEngines.getLogs", logs), &session));
    }

    #[test]
    fn checks_every_secret_reference_node_would() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let takes = |source: Value| {
            let payload = json!({ "source": source });
            let request = json!({ "_tag": "Request", "id": "1", "tag": secret_host::CHECK, "payload": payload, "headers": [] });
            is_local(&request, &session)
        };
        assert!(takes(
            json!({ "provider": "vault", "reference": "op://a/b/c" })
        ));
        // Any text: the provider decides what is a reference.
        assert!(takes(
            json!({ "provider": " vault ", "reference": "anything" })
        ));
        assert!(!takes(json!({ "provider": "vault" })));
        assert!(!takes(json!({ "provider": "vault", "reference": " " })));
        assert!(!takes(json!({ "provider": "va ult", "reference": "a" })));
        assert!(!takes(json!({ "provider": "vault", "reference": "a\nb" })));
        assert!(may_hand_back(secret_host::CHECK));
        assert_eq!(
            crate::rpc_scopes::required_scope(secret_host::CHECK),
            Some(secret_host::CHECK_SCOPE)
        );
    }

    #[test]
    fn answers_every_model_server_request_node_would_and_never_hands_one_back() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let taken = [
            (inference_host::REFRESH, json!({})),
            (inference_host::REFRESH, json!({ "id": " gpu " })),
            (
                inference_host::CHECK_IMAGES,
                json!({ "serverId": "gpu", "model": "m" }),
            ),
        ];
        for (tag, payload) in taken {
            assert!(is_local(&request(tag, payload), &session), "{tag}");
            assert!(!may_hand_back(tag), "{tag}");
        }
        let refused = [
            (inference_host::REFRESH, json!([])),
            (inference_host::REFRESH, json!({ "id": null })),
            (inference_host::REFRESH, json!({ "id": "1gpu" })),
            (inference_host::CHECK_IMAGES, json!({ "serverId": "gpu" })),
            (
                inference_host::CHECK_IMAGES,
                json!({ "serverId": "gpu", "model": " " }),
            ),
        ];
        for (tag, payload) in refused {
            assert!(!is_local(&request(tag, payload), &session), "{tag}");
        }
        for (tag, scope) in inference_host::UNARY {
            assert_eq!(crate::rpc_scopes::required_scope(tag), Some(scope), "{tag}");
        }
    }

    #[test]
    fn takes_only_folder_scans_and_file_writes_it_reads_as_node_does() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let scan = json!({ "workspaceRoot": "C:/w" });
        let write = json!({ "cwd": "C:/w", "relativePath": "a.txt", "contents": "" });
        for (tag, valid) in [(WORKSPACE_SCAN_FOLDERS, scan), (PROJECTS_WRITE_FILE, write)] {
            assert!(is_local(&request(tag, valid), &session), "{tag}");
            assert!(!is_local(&request(tag, json!({})), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
    }

    #[test]
    fn takes_the_device_service_methods_and_may_hand_them_back() {
        use crate::device::device_service::rpc;
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let valid = json!({ "threadId": "t", "deviceId": "d", "platform": "ios", "type": "shake" });
        let tags = rpc::UNARY.iter().map(|(tag, _)| *tag);
        for tag in tags.chain([rpc::SUBSCRIBE_DEVICE_STATE]) {
            assert!(is_local(&request(tag, valid.clone()), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
        let blank = json!({ "deviceId": "" });
        assert!(!is_local(&request(rpc::DEVICE_DETAIL, blank), &session));
    }

    #[test]
    fn takes_device_methods_only_without_a_secret_reference_or_this_machine() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let secret = json!({ "secretRef": "a" });
        for (tag, field) in [
            (crate::device_eas_account::DEVICE_EAS_ACCOUNT, "accessToken"),
            (
                crate::device_simlock_identity::DEVICE_SIMLOCK_IDENTITY,
                "agentToken",
            ),
        ] {
            assert!(
                is_local(&request(tag, json!({ field: "fake" })), &session),
                "{tag}"
            );
            let payload = json!({ field: secret.clone() });
            assert!(!is_local(&request(tag, payload), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
        let tag = crate::device_test_host::DEVICE_TEST_HOST;
        let host = |id: &str| json!({ "kind": "ssh", "id": id, "label": "Mac", "target": "mac" });
        assert!(is_local(&request(tag, host("mac")), &session));
        assert!(!is_local(&request(tag, host("local")), &session));
        assert!(may_hand_back(tag));
    }

    #[test]
    fn takes_only_editor_requests_node_keeps_as_they_are() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": "shell.openInEditor", "payload": payload, "headers": [] });
        let valid = json!({ "cwd": "/p", "editor": "vscode" });
        assert!(is_local(&request(valid), &session));
        let unknown = json!({ "cwd": "/p", "editor": "nano" });
        assert!(!is_local(&request(unknown), &session));
    }

    /// The only test that starts the process's own terminals.
    #[tokio::test]
    async fn takes_terminal_requests_node_keeps_as_they_are_once_the_terminals_are_here() {
        use crate::terminal_rpc::{TERMINALS, node_routes};

        struct NoPty;
        impl crate::terminal_pty::PtyAdapter for NoPty {
            fn name(&self) -> &'static str {
                "none"
            }

            fn spawn(
                &self,
                _: &crate::terminal_pty::PtySpawn,
            ) -> Result<Arc<dyn crate::terminal_pty::PtyProcess>, String> {
                Err("this test opens no terminal".to_owned())
            }
        }

        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: &Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let ids = |fields: Value| {
            let mut input = json!({ "threadId": "thread-1", "terminalId": "term-1" });
            if let (Some(input), Value::Object(fields)) = (input.as_object_mut(), fields) {
                input.extend(fields);
            }
            input
        };
        let cases = [
            (
                "terminal.open",
                ids(json!({ "cwd": "/p" })),
                ids(json!({ "cwd": " /p" })),
            ),
            (
                "terminal.attach",
                ids(json!({})),
                ids(json!({ "maxHistoryBytes": -1 })),
            ),
            (
                "terminal.observe",
                ids(json!({})),
                json!({ "threadId": "thread-1" }),
            ),
            (
                "terminal.write",
                ids(json!({ "data": "ls\r" })),
                ids(json!({ "data": "" })),
            ),
            (
                "terminal.resize",
                ids(json!({ "cols": 80, "rows": 24 })),
                ids(json!({ "cols": 0, "rows": 24 })),
            ),
            (
                "terminal.clear",
                ids(json!({})),
                json!({ "threadId": "thread-1" }),
            ),
            (
                "terminal.close",
                json!({ "threadId": "thread-1" }),
                ids(json!({ "deleteHistory": "yes" })),
            ),
            ("subscribeTerminalMetadata", json!({}), json!([])),
        ];
        for (tag, valid, _) in &cases {
            assert!(!is_local(&request(tag, valid), &session), "{tag}");
        }

        let Ok(dir) = tempfile::tempdir() else {
            panic!("no temporary folder");
        };
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let folders = json!({
            "logsDir": folder("logs"), "managedBinaryCacheDir": folder("cache"),
            "managedBinaryToolsDir": folder("tools"),
        });
        let node = Arc::new(crate::node_calls::NodeCalls::default());
        let routes = node_routes(Router::new(), &TERMINALS, &node, Some(Arc::new(NoPty)));
        let mut internal = Session::new(Arc::new(routes), Vec::new());
        internal.handle_value(&request("internal.terminal.start", &folders));
        let started = FromServer::Exit {
            request_id: RequestId::String("1".into()),
            exit: Exit::Success(json!(true)),
        };
        assert_eq!(internal.next().await, started);

        for (tag, valid, refused) in &cases {
            assert!(is_local(&request(tag, valid), &session), "{tag}");
            assert!(!is_local(&request(tag, refused), &session), "{tag}");
        }
        TERMINALS.shutdown().await;
    }

    #[test]
    fn takes_only_canonical_task_and_workspace_writes() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let valid = json!({
            "id": "t", "projectId": "p", "title": "T", "status": "todo", "teamId": "a",
            "kind": "note", "message": "m", "state": "{}",
            "requestId": "r", "clientId": "c", "fromProjectId": "a", "toProjectId": "b",
            "groupId": "g",
        });
        for (tag, key) in [
            ("tasks.subscribe", "projectId"),
            ("tasks.create", "title"),
            ("tasks.update", "id"),
            ("tasks.setStatus", "id"),
            ("tasks.claim", "teamId"),
            ("tasks.confirm", "id"),
            ("tasks.assign", "id"),
            ("tasks.addUpdate", "message"),
            ("tasks.delete", "id"),
            ("teamWorkspace.save", "projectId"),
            ("teamWorkspace.claimRequest", "projectId"),
            ("teamWorkspace.releaseRequest", "projectId"),
            ("teamWorkspace.moveTeam", "toProjectId"),
        ] {
            let request = |payload: &Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
            let mut valid = valid.clone();
            if tag == "tasks.assign" {
                valid["assignedAgent"] = json!(null);
            }
            assert!(is_local(&request(&valid), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
            for bad in [json!(" x "), json!(""), json!(1), json!(null)] {
                let mut payload = valid.clone();
                payload[key] = bad;
                assert!(!is_local(&request(&payload), &session), "{tag} {payload}");
            }
        }
    }

    #[test]
    fn takes_every_repository_method_with_an_object_and_may_hand_it_back() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        for (tag, _) in source_control_rpc::METHODS {
            let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
            assert!(is_local(&request(json!({})), &session), "{tag}");
            assert!(!is_local(&request(json!(null)), &session), "{tag}");
            assert!(!is_local(&request(json!([])), &session), "{tag}");
            assert!(may_hand_back(tag), "{tag}");
        }
    }

    #[test]
    fn takes_only_a_valid_vcs_status_input_for_branches() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        // Node answers it: its refresh also invalidates the detailed status it still owns.
        const REFRESH_VCS_BRANCH: &str = "vcs.refreshBranch";
        let refresh = json!({ "_tag": "Request", "id": "1", "tag": REFRESH_VCS_BRANCH, "payload": { "cwd": "C:/r" }, "headers": [] });
        assert!(!is_local(&refresh, &session));
        assert!(!may_hand_back(REFRESH_VCS_BRANCH));
        {
            let tag = SUBSCRIBE_VCS_BRANCH;
            let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
            assert!(is_local(&request(json!({ "cwd": "C:/r" })), &session));
            assert!(is_local(
                &request(json!({ "cwd": "C:/r", "extra": 1 })),
                &session
            ));
            for payload in [
                json!({}),
                json!({ "cwd": "" }),
                json!({ "cwd": " C:/r" }),
                json!({ "cwd": 1 }),
                json!(null),
            ] {
                assert!(!is_local(&request(payload.clone()), &session), "{payload}");
            }
            assert!(may_hand_back(tag));
        }
    }

    #[test]
    fn takes_only_valid_diff_file_contents_input() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": GET_DIFF_FILE_CONTENTS, "payload": payload, "headers": [] });
        let valid = json!({
            "cwd": "C:/r", "sourceKind": "working-tree", "changeType": "change",
            "baseRef": null, "headRef": null, "oldPath": " a", "newPath": "a "
        });
        assert!(is_local(&request(valid.clone()), &session));
        let with = |key: &str, value: Value| {
            let mut payload = valid.clone();
            payload[key] = value;
            request(payload)
        };
        assert!(is_local(&with("baseRef", json!("main")), &session));
        assert!(is_local(&with("sourceKind", json!("commit")), &session));
        assert!(is_local(
            &with("changeType", json!("rename-pure")),
            &session
        ));
        for (key, value) in [
            ("cwd", json!(" C:/r")),
            ("cwd", json!("")),
            ("sourceKind", json!("staged")),
            ("changeType", json!("modified")),
            ("baseRef", json!(" main")),
            ("baseRef", json!("")),
            ("headRef", json!(1)),
            ("oldPath", json!("")),
            ("newPath", json!(null)),
        ] {
            assert!(
                !is_local(&with(key, value.clone()), &session),
                "{key} {value}"
            );
        }
        let mut missing = valid.clone();
        missing
            .as_object_mut()
            .map(|payload| payload.remove("headRef"));
        assert!(!is_local(&request(missing), &session));
        assert!(may_hand_back(GET_DIFF_FILE_CONTENTS));
    }

    #[test]
    fn takes_the_server_config_and_forwards_a_payload_node_rejects() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let tag = crate::server_get_config::SERVER_GET_CONFIG;
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({})), &session));
        assert!(!is_local(&request(json!([])), &session));
        assert!(!is_local(&request(Value::Null), &session));
        assert!(may_hand_back(tag));
    }

    #[test]
    fn settings_and_turn_diffs_forward_inputs_node_rejects() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let taken = |tag: &str, payload: Value| {
            is_local(
                &json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] }),
                &session,
            )
        };
        assert!(taken(GET_SETTINGS, json!({})));
        assert!(!taken(GET_SETTINGS, json!(null)));
        let turns = json!({ "threadId": "t", "fromTurnCount": 0, "toTurnCount": 1 });
        assert!(taken(GET_TURN_DIFF, turns.clone()));
        assert!(taken(GET_FULL_THREAD_DIFF, turns));
        assert!(!taken(
            GET_TURN_DIFF,
            json!({ "threadId": "t", "toTurnCount": 1 })
        ));
        assert!(!taken(GET_FULL_THREAD_DIFF, json!({ "threadId": "t" })));
    }

    #[test]
    fn probe_takes_object_payloads_only() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": SERVER_PROBE, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({})), &session));
        assert!(is_local(&request(json!({ "extra": 1 })), &session));
        assert!(!is_local(&request(json!(null)), &session));
        assert!(!is_local(&request(json!([])), &session));
        assert!(!may_hand_back(SERVER_PROBE));
    }

    #[test]
    fn takes_an_agent_session_scan_with_an_object_payload() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": AGENT_SESSIONS_SCAN, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({})), &session));
        assert!(!is_local(&request(json!(null)), &session));
        assert!(!is_local(&request(json!([])), &session));
        assert!(may_hand_back(AGENT_SESSIONS_SCAN));
    }

    #[test]
    fn takes_an_agent_session_import_that_node_reads_as_it_is() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": AGENT_SESSIONS_IMPORT, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({ "projectId": "p" })), &session));
        for refused in [
            json!({}),
            json!(null),
            json!({ "projectId": 1 }),
            json!({ "projectId": "" }),
        ] {
            assert!(!is_local(&request(refused), &session));
        }
        assert!(may_hand_back(AGENT_SESSIONS_IMPORT));
    }

    #[test]
    fn usage_summary_takes_every_valid_input() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": GET_USAGE_SUMMARY, "payload": payload, "headers": [] });
        let input = |since_day: &str| json!({ "sinceDay": since_day, "untilDay": "2026-03-08", "timeZone": "UTC" });
        assert!(is_local(&request(input("2026-03-09")), &session));
        assert!(is_local(&request(input("2026-03-00")), &session));
        // The handler scans or hands back.
        assert!(is_local(&request(input("2026-03-01")), &session));
        assert!(!is_local(&request(json!(null)), &session));
        assert!(may_hand_back(GET_USAGE_SUMMARY));
    }

    #[test]
    fn refresh_usage_rates_takes_object_payloads_only() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": REFRESH_USAGE_RATES, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({})), &session));
        assert!(!is_local(&request(json!(null)), &session));
        assert!(!is_local(&request(json!([])), &session));
        // The handler loads saved rates or hands back.
        assert!(may_hand_back(REFRESH_USAGE_RATES));
    }

    #[test]
    fn takes_environment_tool_inputs_node_decodes() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let taken = |tag: &str, payload: Value| {
            assert!(may_hand_back(tag), "{tag}");
            is_local(
                &json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] }),
                &session,
            )
        };
        let contents = json!({ "cwd": "C:/p", "query": "x", "limit": 10, "caseSensitive": false, "wholeWord": false, "useRegex": false });
        assert!(taken(SEARCH_CONTENTS, contents));
        assert!(!taken(
            SEARCH_CONTENTS,
            json!({ "cwd": "C:/p", "query": "x" })
        ));
        assert!(taken(GET_DIFF_PREVIEW, json!({ "cwd": "C:/p" })));
        assert!(!taken(GET_DIFF_PREVIEW, json!({ "cwd": 1 })));
        assert!(taken(SEARCH_ACP_REGISTRY, json!({ "query": "" })));
        assert!(!taken(SEARCH_ACP_REGISTRY, json!({})));
        assert!(taken(PREPARE_ACP_AGENT, json!({ "agentId": "gemini" })));
        assert!(!taken(PREPARE_ACP_AGENT, json!({ "agentId": "../x" })));
        // The connection has to see the reports only Node reads.
        assert!(taken(REPORT_CLIENT_ACTIVITY, json!({ "clientId": "c" })));
        assert!(taken(UNINSTALL_ACP_BINARY, json!({ "agentId": "gemini" })));
        assert!(!taken(UNINSTALL_ACP_BINARY, json!({ "agentId": "../x" })));
        assert!(taken(LIST_AGENT_ASSETS, json!({})));
        assert!(!taken(LIST_AGENT_ASSETS, json!({ "projectRoots": 1 })));
        assert!(taken(REMOVE_AGENT_SKILL, json!({ "slug": "s" })));
        for tag in [
            INSTALL_AGENT_SKILL,
            REMOVE_AGENT_SKILL,
            UPDATE_AGENT_SKILL,
            REMOVE_AGENT_MCP_SERVER,
            SET_AGENT_MCP_SERVER_ENABLED,
        ] {
            assert!(!taken(tag, json!({})), "{tag}");
        }
    }

    #[test]
    fn takes_list_entries_forms_node_decodes() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": LIST_ENTRIES, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(json!({ "cwd": "C:/p", "directoryPath": "" })),
            &session
        ));
        assert!(is_local(&request(json!({ "cwd": " C:/p" })), &session));
        assert!(is_local(
            &request(json!({ "cwd": "C:/p", "directoryPath": null })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "C:/p", "directoryPath": 1 })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": " C:/p", "directoryPath": "" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "", "directoryPath": "" })),
            &session
        ));
        assert!(may_hand_back(LIST_ENTRIES));
        assert!(!is_local(&json!({ "_tag": "Ping" }), &session));
        assert!(!is_local(
            &json!({ "_tag": "Ack", "requestId": "1" }),
            &session
        ));
    }

    #[test]
    fn takes_only_valid_list_refs_input() {
        assert!(is_valid_list_refs(&json!({ "cwd": "C:/r" })));
        assert!(is_valid_list_refs(&json!({
            "cwd": "C:/r", "query": "ma", "cursor": 0, "limit": 200,
            "includeMatchingRemoteRefs": true, "refKind": "local", "refresh": false
        })));
        assert!(!is_valid_list_refs(&json!({})));
        assert!(!is_valid_list_refs(&json!({ "cwd": " C:/r" })));
        assert!(!is_valid_list_refs(&json!({ "cwd": "C:/r", "query": "" })));
        assert!(!is_valid_list_refs(&json!({ "cwd": "C:/r", "limit": 0 })));
        assert!(!is_valid_list_refs(&json!({ "cwd": "C:/r", "limit": 201 })));
        assert!(!is_valid_list_refs(&json!({ "cwd": "C:/r", "cursor": -1 })));
        assert!(!is_valid_list_refs(
            &json!({ "cwd": "C:/r", "refKind": "tags" })
        ));
        assert!(!is_valid_list_refs(&json!({ "cwd": "C:/r", "refresh": 1 })));
    }

    #[test]
    fn takes_only_valid_branch_commits_input() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": REVIEW_BRANCH_COMMITS, "payload": payload, "headers": [] });
        assert!(is_local(&request(json!({ "cwd": "C:/r" })), &session));
        assert!(is_local(
            &request(json!({ "cwd": "C:/r", "baseRef": "origin/main" })),
            &session
        ));
        assert!(is_local(
            &request(json!({ "cwd": "C:/r", "baseRef": "main\u{a0}" })),
            &session
        ));
        assert!(!is_local(&request(json!({})), &session));
        assert!(!is_local(&request(json!({ "cwd": "" })), &session));
        assert!(!is_local(&request(json!({ "cwd": "C:/r " })), &session));
        assert!(!is_local(
            &request(json!({ "cwd": "C:/r", "baseRef": "" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "C:/r", "baseRef": " main" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "C:/r", "baseRef": null })),
            &session
        ));
        assert!(may_hand_back(REVIEW_BRANCH_COMMITS));
    }

    #[test]
    fn takes_only_valid_workflow_script_input() {
        assert!(is_valid_workflow_script(
            &json!({ "threadId": "t", "scriptPath": "/h/.claude/projects/a.js" })
        ));
        assert!(!is_valid_workflow_script(&json!({ "scriptPath": "/a.js" })));
        assert!(!is_valid_workflow_script(
            &json!({ "threadId": "t", "scriptPath": " /a.js" })
        ));
        assert!(!is_valid_workflow_script(
            &json!({ "threadId": "", "scriptPath": "/a.js" })
        ));
    }

    #[test]
    fn takes_only_valid_thread_ids() {
        assert!(is_valid_thread_ids(&json!({ "threadIds": [] })));
        assert!(is_valid_thread_ids(&json!({ "threadIds": ["t-1", "t-2"] })));
        assert!(!is_valid_thread_ids(&json!({})));
        assert!(!is_valid_thread_ids(&json!({ "threadIds": [""] })));
        assert!(!is_valid_thread_ids(&json!({ "threadIds": [" t-1"] })));
        assert!(!is_valid_thread_ids(&json!({ "threadIds": [1] })));
        assert!(!is_valid_thread_ids(
            &json!({ "threadIds": vec!["t"; THREAD_IDS_LIMIT + 1] })
        ));
    }

    #[test]
    fn takes_only_valid_turn_item_input() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": GET_TURN_ITEM, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(json!({ "threadId": "t-1", "itemId": "i-1" })),
            &session
        ));
        assert!(is_local(
            &request(json!({ "threadId": "t-1", "itemId": "i-1", "revision": "r" })),
            &session
        ));
        assert!(!is_local(&request(json!({ "threadId": "t-1" })), &session));
        assert!(!is_local(
            &request(json!({ "threadId": "", "itemId": "i-1" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "threadId": "t-1", "itemId": "i-1 " })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "threadId": "t-1", "itemId": 1 })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "threadId": "t-1", "itemId": "i-1", "revision": null })),
            &session
        ));
        assert!(may_hand_back(GET_TURN_ITEM));
    }

    #[test]
    fn takes_only_valid_shell_snapshot_rpcs_input() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |tag: &str, payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(GET_THREAD_FAMILY, json!({ "threadId": "t-1" })),
            &session
        ));
        assert!(!is_local(
            &request(GET_THREAD_FAMILY, json!({ "threadId": " t-1" })),
            &session
        ));
        assert!(!is_local(&request(GET_THREAD_FAMILY, json!({})), &session));
        assert!(is_local(
            &request(SUBSCRIBE_SERVER_LIFECYCLE, json!({})),
            &session
        ));
        assert!(!is_local(
            &request(SUBSCRIBE_SERVER_LIFECYCLE, json!(null)),
            &session
        ));
        assert!(is_local(
            &request(GET_ARCHIVED_SHELL_SNAPSHOT, json!({})),
            &session
        ));
        assert!(!is_local(
            &request(GET_ARCHIVED_SHELL_SNAPSHOT, json!(null)),
            &session
        ));
        let before = json!({ "settledAt": "2026-01-01T00:00:00.000Z" });
        assert!(is_local(
            &request(
                GET_OLDER_SETTLED_THREADS,
                json!({ "before": before, "limit": 10 })
            ),
            &session
        ));
        assert!(!is_local(
            &request(
                GET_OLDER_SETTLED_THREADS,
                json!({ "before": before, "limit": 51 })
            ),
            &session
        ));
        assert!(is_local(
            &request(GET_NATIVE_CHILD_WORK, json!({ "threadId": "t-1" })),
            &session
        ));
        assert!(!is_local(
            &request(GET_NATIVE_CHILD_WORK, json!({ "threadId": " t-1" })),
            &session
        ));
        assert!(!is_local(
            &request(GET_NATIVE_CHILD_WORK, json!({})),
            &session
        ));
        assert!(is_local(
            &request(GET_WORKTREE_THREAD_IDS, json!({ "worktreePath": "C:\\wt" })),
            &session
        ));
        assert!(!is_local(
            &request(
                GET_WORKTREE_THREAD_IDS,
                json!({ "worktreePath": " C:\\wt" })
            ),
            &session
        ));
        for tag in [
            GET_THREAD_FAMILY,
            GET_ARCHIVED_SHELL_SNAPSHOT,
            GET_OLDER_SETTLED_THREADS,
            GET_NATIVE_CHILD_WORK,
            GET_WORKTREE_THREAD_IDS,
        ] {
            assert!(may_hand_back(tag));
            assert!(crate::rpc_scopes::required_scope(tag).is_some(), "{tag}");
        }
    }

    #[test]
    fn takes_task_folder_additions_node_would_keep_as_is() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let tag = WORKSPACE_ADD_TASK_FOLDER_REPOSITORY;
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let valid = json!({ "threadId": "t", "repositoryPath": "/repo" });
        assert!(is_local(&request(valid), &session));
        for payload in [
            json!({ "threadId": " t", "repositoryPath": "/repo" }),
            json!({ "threadId": "t", "repositoryPath": "/repo\n" }),
            json!({ "threadId": "t", "repositoryPath": "" }),
            json!({ "threadId": 1, "repositoryPath": "/repo" }),
            json!({ "repositoryPath": "/repo" }),
        ] {
            assert!(!is_local(&request(payload.clone()), &session), "{payload}");
        }
        assert!(may_hand_back(tag));
        assert_eq!(
            crate::rpc_scopes::required_scope(tag),
            Some("source-control:write")
        );
    }

    #[test]
    fn takes_only_valid_browse_input() {
        assert!(is_valid_browse(&json!({ "partialPath": "C:/p/" })));
        assert!(is_valid_browse(
            &json!({ "partialPath": "./a", "cwd": "C:/p" })
        ));
        assert!(!is_valid_browse(&json!({ "partialPath": "" })));
        assert!(!is_valid_browse(&json!({ "partialPath": " C:/p" })));
        assert!(!is_valid_browse(
            &json!({ "partialPath": "./a", "cwd": "" })
        ));
        assert!(!is_valid_browse(&json!({ "partialPath": "./a", "cwd": 1 })));
        assert!(!is_valid_browse(
            &json!({ "partialPath": "a".repeat(PATH_MAX_LENGTH + 1) })
        ));
    }

    #[test]
    fn takes_only_valid_metadata_batches() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": GET_METADATA, "payload": payload, "headers": [] });
        let long = "a".repeat(PATH_MAX_LENGTH);
        let too_long = "\u{00e9}".repeat(PATH_MAX_LENGTH + 1);
        assert!(is_local(
            &request(json!({ "paths": ["/a", long] })),
            &session
        ));
        assert!(!is_local(&request(json!({ "paths": [] })), &session));
        assert!(!is_local(&request(json!({ "paths": [""] })), &session));
        assert!(!is_local(&request(json!({ "paths": [" /a"] })), &session));
        assert!(!is_local(
            &request(json!({ "paths": ["/a\u{feff}"] })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "paths": [too_long] })),
            &session
        ));
        assert!(!is_local(&request(json!({ "paths": [1] })), &session));
        let batch: Vec<String> = (0..=METADATA_BATCH_LIMIT)
            .map(|i| format!("/{i}"))
            .collect();
        assert!(!is_local(&request(json!({ "paths": batch })), &session));
    }

    #[test]
    fn encodes_metadata_like_node() {
        assert_eq!(
            metadata_json(Some(EntryMetadata::File {
                byte_length: 3,
                mime_type: Some("image/png")
            }))
            .to_string(),
            r#"{"kind":"file","byteLength":3,"mimeType":"image/png"}"#
        );
        assert_eq!(
            metadata_json(Some(EntryMetadata::File {
                byte_length: 0,
                mime_type: None
            }))
            .to_string(),
            r#"{"kind":"file","byteLength":0}"#
        );
        assert_eq!(metadata_json(None), Value::Null);
    }

    #[test]
    fn takes_only_valid_read_files() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": READ_FILE, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(json!({ "cwd": "/p", "relativePath": " a" })),
            &session
        ));
        assert!(is_local(
            &request(json!({ "cwd": "/p", "relativePath": "a", "allowMissing": true })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": " /p", "relativePath": "a" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "/p", "relativePath": "" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "/p", "relativePath": "a", "allowMissing": "yes" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "/p", "relativePath": "a".repeat(PATH_MAX_LENGTH + 1) })),
            &session
        ));
    }

    #[test]
    fn recognizes_a_hand_back() {
        let id = RequestId::String("7".into());
        let Failure::Die(defect) = hand_back_because(HandBack::Io) else {
            panic!("a hand-back is a defect");
        };
        let handed_back = FromServer::Exit {
            request_id: id.clone(),
            exit: Exit::die(defect),
        };
        assert_eq!(deferred_request(&handed_back), Some(&id));
        let failed = FromServer::Exit {
            request_id: id,
            exit: Exit::die(json!({ "_tag": "Other" })),
        };
        assert_eq!(deferred_request(&failed), None);
        assert_eq!(deferred_reason(&failed), None);
    }

    fn exit_with(failure: Failure) -> FromServer {
        let Failure::Die(defect) = failure else {
            panic!("a hand-back is a defect");
        };
        FromServer::Exit {
            request_id: RequestId::String("8".into()),
            exit: Exit::die(defect),
        }
    }

    #[test]
    fn hand_back_without_a_reason_is_the_defect_it_always_was() {
        assert_eq!(hand_back(), Failure::Die(json!({ "_tag": "OrtresdDefer" })));
        let reply = exit_with(hand_back());
        assert!(deferred_request(&reply).is_some());
        assert_eq!(deferred_reason(&reply), Some("other"));
    }

    #[test]
    fn a_hand_back_carries_its_reason_and_is_still_recognized() {
        for (reason, code) in [
            (HandBack::Locale, "locale"),
            (HandBack::NoGit, "no_git"),
            (HandBack::Db, "db"),
            (HandBack::Gate, "gate"),
            (HandBack::NodeCall, "node_call"),
            (HandBack::NotInProject, "not_in_project"),
            (HandBack::Lease, "lease"),
            (HandBack::Busy, "busy"),
            (HandBack::Unsupported, "unsupported"),
            (HandBack::Io, "io"),
        ] {
            let reply = exit_with(hand_back_because(reason));
            assert!(deferred_request(&reply).is_some(), "{code}");
            assert_eq!(deferred_reason(&reply), Some(code));
        }
    }

    #[test]
    fn a_stripped_hand_back_encodes_as_before() {
        let mut reply = exit_with(hand_back_because(HandBack::Locale));
        strip_reason(&mut reply);
        assert_eq!(
            reply.encode().to_string(),
            exit_with(hand_back()).encode().to_string()
        );
        // Other defects keep every field.
        let mut other = FromServer::Exit {
            request_id: RequestId::String("8".into()),
            exit: Exit::die(json!({ "_tag": "Other", "reason": "x" })),
        };
        let before = other.clone();
        strip_reason(&mut other);
        assert_eq!(other, before);
    }
}
