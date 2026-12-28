#![allow(dead_code)]
//! Ported from `packages/provider-acp/src/server/clientPolicy.ts`.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `AcpRuntimePolicy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRuntimePolicy {
    pub runtime_mode: String,
    pub cwd: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub approval_policy: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub sandbox_policy: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Value>,
}

fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// `AcpPermissionDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpPermissionDisposition {
    Allow,
    Ask,
    Deny,
}

/// `unknownRecord`.
pub fn unknown_record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn is_absolute_path(path: &str) -> bool {
    Path::new(path).is_absolute() || (cfg!(windows) && path.starts_with(['\\', '/']))
}

/// `resolveAcpPermissionPath`.
fn resolve_acp_permission_path(path: &str, cwd: Option<&str>) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_absolute_path(trimmed) {
        return Some(trimmed.to_string());
    }
    let cwd = cwd?;
    if cwd.trim().is_empty() {
        return None;
    }
    let separator = std::path::MAIN_SEPARATOR;
    if cwd.ends_with(separator) {
        Some(format!("{cwd}{trimmed}"))
    } else {
        Some(format!("{cwd}{separator}{trimmed}"))
    }
}

/// `acpPathIsWithinRoot`.
fn acp_path_is_within_root(path: &Path, root: &Path) -> bool {
    match path.strip_prefix(root) {
        Ok(relative) => {
            !relative.is_absolute()
                && !relative
                    .components()
                    .any(|component| matches!(component, Component::ParentDir))
        }
        Err(_) => false,
    }
}

/// `acpCanonicalPathForContainment`: canonicalize existing ancestors for symlink-aware checks of
/// new paths; fail closed on errors.
fn acp_canonical_path_for_containment(path: &str) -> Option<PathBuf> {
    let absolute = if is_absolute_path(path) {
        PathBuf::from(path)
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut candidate = resolve_symlinks_before_parent_dirs(&absolute)?;
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();

    loop {
        match std::fs::canonicalize(&candidate) {
            Ok(mut resolved) => {
                for part in missing_suffix.iter().rev() {
                    resolved.push(part);
                }
                return Some(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }

        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => return None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }

        let parent = candidate.parent()?.to_path_buf();
        if parent == candidate {
            return None;
        }
        let name = candidate.file_name()?.to_os_string();
        missing_suffix.push(name);
        candidate = parent;
    }
}

/// Walks `path` one segment at a time, following each symlink before any later `..`, so `..`
/// climbs out of where a link really points. Windows path APIs drop `link\..` by text before
/// following `link`, which let a path through an escaping directory link pass as inside the root.
fn resolve_symlinks_before_parent_dirs(path: &Path) -> Option<PathBuf> {
    if !path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Some(path.to_path_buf());
    }
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
            Component::Normal(name) => {
                resolved.push(name);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        resolved = std::fs::canonicalize(&resolved).ok()?;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(resolved)
}

/// `AcpPolicyOperation`.
struct AcpPolicyOperation<'a> {
    kind: Option<&'a str>,
    locations: Option<&'a [AcpPolicyLocation]>,
}

struct AcpPolicyLocation {
    path: String,
}

/// `acpPolicyRequiresApproval`.
fn acp_policy_requires_approval(runtime_policy: &AcpRuntimePolicy) -> bool {
    match &runtime_policy.approval_policy {
        None => runtime_policy.runtime_mode == "approval-required",
        Some(policy) => policy.as_str() != Some("never"),
    }
}

/// `isAcpReadKind`.
fn is_acp_read_kind(tool_kind: &str) -> bool {
    matches!(tool_kind, "read" | "search" | "think")
}

/// `acpReadDisposition`: reads never ask; an absent sandbox implies read-only in
/// approval-required mode.
fn acp_read_disposition(runtime_policy: &AcpRuntimePolicy) -> AcpPermissionDisposition {
    let kind = runtime_policy
        .sandbox_policy
        .as_ref()
        .and_then(unknown_record)
        .and_then(|policy| policy.get("type"));
    match kind {
        None => AcpPermissionDisposition::Allow,
        Some(Value::String(kind))
            if matches!(
                kind.as_str(),
                "readOnly" | "workspaceWrite" | "dangerFullAccess" | "externalSandbox"
            ) =>
        {
            AcpPermissionDisposition::Allow
        }
        _ => AcpPermissionDisposition::Deny,
    }
}

/// `acpWorkspaceWriteAllowsMutation`.
fn acp_workspace_write_allows_mutation(
    runtime_policy: &AcpRuntimePolicy,
    sandbox_policy: &Map<String, Value>,
    locations: Option<&[AcpPolicyLocation]>,
) -> bool {
    let process_cwd = std::env::current_dir()
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    let cwd = runtime_policy
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.trim().is_empty())
        .and_then(|cwd| resolve_acp_permission_path(cwd, process_cwd.as_deref()));
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(cwd) = cwd.as_deref()
        && let Some(canonical_cwd) = acp_canonical_path_for_containment(cwd)
    {
        roots.push(canonical_cwd);
    }
    let mut writable_roots: Vec<&Value> = Vec::new();
    if let Some(values) = sandbox_policy
        .get("writableRoots")
        .and_then(Value::as_array)
    {
        writable_roots.extend(values);
    }
    if let Some(values) = runtime_policy
        .workspace
        .as_ref()
        .and_then(unknown_record)
        .and_then(|workspace| workspace.get("extraRoots"))
        .and_then(Value::as_array)
    {
        writable_roots.extend(values);
    }
    for writable_root in writable_roots {
        let Some(writable_root) = writable_root.as_str() else {
            continue;
        };
        let Some(resolved) = resolve_acp_permission_path(writable_root, cwd.as_deref()) else {
            continue;
        };
        if let Some(canonical_root) = acp_canonical_path_for_containment(&resolved) {
            roots.push(canonical_root);
        }
    }
    if roots.is_empty() {
        return false;
    }
    let Some(locations) = locations else {
        return false;
    };
    if locations.is_empty() {
        return false;
    }
    for location in locations {
        let Some(resolved) = resolve_acp_permission_path(&location.path, cwd.as_deref()) else {
            return false;
        };
        let Some(canonical_path) = acp_canonical_path_for_containment(&resolved) else {
            return false;
        };
        if !roots
            .iter()
            .any(|root| acp_path_is_within_root(&canonical_path, root))
        {
            return false;
        }
    }
    true
}

/// `acpOperationDisposition`.
fn acp_operation_disposition(
    runtime_policy: &AcpRuntimePolicy,
    operation: AcpPolicyOperation<'_>,
) -> AcpPermissionDisposition {
    let tool_kind = operation.kind.unwrap_or("other");
    if is_acp_read_kind(tool_kind) {
        return acp_read_disposition(runtime_policy);
    }
    if acp_policy_requires_approval(runtime_policy) {
        return AcpPermissionDisposition::Ask;
    }

    let sandbox_policy = runtime_policy
        .sandbox_policy
        .as_ref()
        .and_then(unknown_record);
    match sandbox_policy.and_then(|policy| policy.get("type")) {
        Some(Value::String(kind)) if kind == "readOnly" => AcpPermissionDisposition::Deny,
        Some(Value::String(kind)) if kind == "workspaceWrite" => {
            if !is_acp_mutation_kind(tool_kind) {
                return AcpPermissionDisposition::Deny;
            }
            let Some(sandbox_policy) = sandbox_policy else {
                return AcpPermissionDisposition::Deny;
            };
            if acp_workspace_write_allows_mutation(
                runtime_policy,
                sandbox_policy,
                operation.locations,
            ) {
                AcpPermissionDisposition::Allow
            } else {
                AcpPermissionDisposition::Deny
            }
        }
        Some(Value::String(kind)) if kind == "dangerFullAccess" || kind == "externalSandbox" => {
            AcpPermissionDisposition::Allow
        }
        None => {
            if runtime_policy.runtime_mode == "approval-required" {
                return AcpPermissionDisposition::Deny;
            }
            if runtime_policy.runtime_mode == "auto-accept-edits"
                && runtime_policy.approval_policy.is_none()
                && !is_acp_mutation_kind(tool_kind)
            {
                return AcpPermissionDisposition::Ask;
            }
            AcpPermissionDisposition::Allow
        }
        _ => AcpPermissionDisposition::Deny,
    }
}

/// `isAcpMutationKind`.
fn is_acp_mutation_kind(tool_kind: &str) -> bool {
    matches!(tool_kind, "edit" | "delete" | "move")
}

/// `acpPermissionDisposition`.
pub fn acp_permission_disposition(
    runtime_policy: &AcpRuntimePolicy,
    request: &Value,
) -> AcpPermissionDisposition {
    let tool_call = request.get("toolCall");
    let kind = tool_call
        .and_then(|tool_call| tool_call.get("kind"))
        .and_then(Value::as_str);
    let locations = tool_call
        .and_then(|tool_call| tool_call.get("locations"))
        .and_then(Value::as_array)
        .map(|locations| {
            locations
                .iter()
                .map(|location| AcpPolicyLocation {
                    path: location
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .collect::<Vec<_>>()
        });
    acp_operation_disposition(
        runtime_policy,
        AcpPolicyOperation {
            kind,
            locations: locations.as_deref(),
        },
    )
}

/// `acpMcpToolApprovalElicitationDisposition`.
pub fn acp_mcp_tool_approval_elicitation_disposition(
    runtime_policy: &AcpRuntimePolicy,
    request: &Value,
    native_request_id: Option<&str>,
) -> Option<AcpPermissionDisposition> {
    let mode = request.get("mode").and_then(Value::as_str);
    let codex_approval_kind = request
        .get("_meta")
        .and_then(unknown_record)
        .and_then(|meta| meta.get("codex_approval_kind"))
        .and_then(Value::as_str);
    let native_mcp_request = native_request_id
        .is_some_and(|request_id| request_id.starts_with("mcp_tool_call_approval_"));
    if mode != Some("form") || (codex_approval_kind != Some("mcp_tool_call") && !native_mcp_request)
    {
        return None;
    }
    Some(if acp_policy_requires_approval(runtime_policy) {
        AcpPermissionDisposition::Ask
    } else {
        AcpPermissionDisposition::Allow
    })
}

/// `acpClientExecuteDisposition`.
pub fn acp_client_execute_disposition(
    runtime_policy: &AcpRuntimePolicy,
) -> AcpPermissionDisposition {
    acp_operation_disposition(
        runtime_policy,
        AcpPolicyOperation {
            kind: Some("execute"),
            locations: None,
        },
    )
}

/// `AcpApprovalGrantInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpApprovalGrantInput {
    pub tool_kind: String,
    pub scope: String,
    pub turn_key: String,
}

/// `AcpClientPolicyGrants`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpClientPolicyGrants {
    session_execute: bool,
    turn_execute: Option<String>,
}

impl AcpClientPolicyGrants {
    /// `recordApproval`.
    pub fn record_approval(&mut self, input: &AcpApprovalGrantInput) {
        if input.tool_kind != "execute" {
            return;
        }
        if input.scope == "session" {
            self.session_execute = true;
        } else {
            self.turn_execute = Some(input.turn_key.clone());
        }
    }

    /// `allowsExecute`.
    pub fn allows_execute(&self, turn_key: Option<&str>) -> bool {
        self.session_execute
            || turn_key.is_some_and(|turn_key| self.turn_execute.as_deref() == Some(turn_key))
    }
}

/// `makeAcpClientPolicyGrants`.
pub fn make_acp_client_policy_grants() -> AcpClientPolicyGrants {
    AcpClientPolicyGrants {
        session_execute: false,
        turn_execute: None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn path_string(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn runtime_policy(runtime_mode: &str, cwd: Option<String>) -> AcpRuntimePolicy {
        AcpRuntimePolicy {
            runtime_mode: runtime_mode.to_string(),
            cwd,
            approval_policy: None,
            sandbox_policy: None,
            workspace: None,
        }
    }

    fn workspace_write_policy(cwd: &Path, writable_root: &Path) -> AcpRuntimePolicy {
        AcpRuntimePolicy {
            runtime_mode: "full-access".to_string(),
            cwd: Some(path_string(cwd)),
            approval_policy: Some(json!("never")),
            sandbox_policy: Some(json!({
                "type": "workspaceWrite",
                "writableRoots": [path_string(writable_root)],
                "networkAccess": false,
            })),
            workspace: None,
        }
    }

    fn permission_request(kind: &str, locations: Option<Value>) -> Value {
        let mut tool_call = json!({
            "kind": kind,
            "toolCallId": "permission-tool-call",
        });
        if let Some(locations) = locations {
            tool_call["locations"] = locations;
        }
        json!({
            "options": [],
            "sessionId": "permission-session",
            "toolCall": tool_call,
        })
    }

    #[cfg(unix)]
    fn symlink_file(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    #[cfg(windows)]
    fn symlink_file(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(original, link)
    }

    #[cfg(unix)]
    fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    #[cfg(windows)]
    fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(original, link)
    }

    // TS: auto-allows mutations only when every location is in cwd or an additional writable root
    #[test]
    fn auto_allows_mutations_only_when_every_location_is_in_cwd_or_an_additional_writable_root() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("acp-permission-workspace");
        let writable_root = std::env::current_dir()
            .unwrap()
            .join("acp-additional-writable-root");
        let policy = workspace_write_policy(&cwd, &writable_root);

        assert_eq!(
            acp_permission_disposition(
                &policy,
                &permission_request("edit", Some(json!([{ "path": "src/index.ts" }]))),
            ),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            acp_permission_disposition(
                &policy,
                &permission_request(
                    "delete",
                    Some(json!([{ "path": path_string(&writable_root.join("generated.ts")) }])),
                ),
            ),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            acp_permission_disposition(
                &policy,
                &permission_request(
                    "move",
                    Some(json!([
                        { "path": path_string(&cwd.join("from.ts")) },
                        { "path": path_string(&writable_root.join("to.ts")) },
                    ])),
                ),
            ),
            AcpPermissionDisposition::Allow
        );

        let tracked = AcpRuntimePolicy {
            sandbox_policy: Some(json!({ "type": "workspaceWrite", "networkAccess": false })),
            workspace: Some(json!({ "extraRoots": [path_string(&writable_root)] })),
            ..policy.clone()
        };
        let edit = |path: String| {
            acp_permission_disposition(
                &tracked,
                &permission_request("edit", Some(json!([{ "path": path }]))),
            )
        };
        assert_eq!(
            edit(path_string(&writable_root.join("generated.ts"))),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            edit(path_string(
                &std::env::current_dir()
                    .unwrap()
                    .join("untracked-folder")
                    .join("file.ts")
            )),
            AcpPermissionDisposition::Deny
        );
    }

    // TS: denies missing or out-of-root mutation locations
    #[test]
    fn denies_missing_or_out_of_root_mutation_locations() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("acp-permission-workspace");
        let writable_root = std::env::current_dir()
            .unwrap()
            .join("acp-additional-writable-root");
        let policy = workspace_write_policy(&cwd, &writable_root);
        let outside = std::env::current_dir()
            .unwrap()
            .join("outside-acp-permission-workspace")
            .join("file.ts");

        assert_eq!(
            acp_permission_disposition(&policy, &permission_request("edit", None)),
            AcpPermissionDisposition::Deny
        );
        assert_eq!(
            acp_permission_disposition(
                &policy,
                &permission_request("delete", Some(json!([{ "path": "../escape.ts" }]))),
            ),
            AcpPermissionDisposition::Deny
        );
        assert_eq!(
            acp_permission_disposition(
                &policy,
                &permission_request(
                    "move",
                    Some(json!([
                        { "path": path_string(&cwd.join("inside.ts")) },
                        { "path": path_string(&outside) },
                    ])),
                ),
            ),
            AcpPermissionDisposition::Deny
        );
    }

    // TS: keeps non-mutating workspace permissions and denials unchanged
    #[test]
    fn keeps_non_mutating_workspace_permissions_and_denials_unchanged() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("acp-permission-workspace");
        let writable_root = std::env::current_dir()
            .unwrap()
            .join("acp-additional-writable-root");
        let policy = workspace_write_policy(&cwd, &writable_root);

        assert_eq!(
            acp_permission_disposition(&policy, &permission_request("read", None)),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            acp_permission_disposition(&policy, &permission_request("execute", None)),
            AcpPermissionDisposition::Deny
        );
    }

    // TS: auto-accept-edits approves file changes without locations and asks for the rest
    #[test]
    fn auto_accept_edits_approves_file_changes_without_locations_and_asks_for_the_rest() {
        let cwd = path_string(
            &std::env::current_dir()
                .unwrap()
                .join("acp-permission-workspace"),
        );
        let auto_accept_edits = runtime_policy("auto-accept-edits", Some(cwd));

        for kind in ["edit", "delete", "move"] {
            assert_eq!(
                acp_permission_disposition(&auto_accept_edits, &permission_request(kind, None)),
                AcpPermissionDisposition::Allow
            );
        }
        for kind in ["execute", "fetch", "other"] {
            assert_eq!(
                acp_permission_disposition(&auto_accept_edits, &permission_request(kind, None)),
                AcpPermissionDisposition::Ask
            );
        }
        assert_eq!(
            acp_permission_disposition(&auto_accept_edits, &permission_request("read", None)),
            AcpPermissionDisposition::Allow
        );
        let on_request = AcpRuntimePolicy {
            approval_policy: Some(json!("on-request")),
            ..auto_accept_edits.clone()
        };
        assert_eq!(
            acp_permission_disposition(&on_request, &permission_request("edit", None)),
            AcpPermissionDisposition::Ask
        );
    }

    // TS: auto-allows read-kind permission requests under on-request approval
    #[test]
    fn auto_allows_read_kind_permission_requests_under_on_request_approval() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("acp-permission-workspace");
        let writable_root = std::env::current_dir()
            .unwrap()
            .join("acp-additional-writable-root");
        let policy = workspace_write_policy(&cwd, &writable_root);
        let policies = [
            AcpRuntimePolicy {
                approval_policy: Some(json!("on-request")),
                ..policy.clone()
            },
            AcpRuntimePolicy {
                approval_policy: Some(json!("on-request")),
                sandbox_policy: Some(json!({ "type": "readOnly" })),
                ..policy.clone()
            },
            runtime_policy("approval-required", Some(path_string(&cwd))),
        ];

        for runtime_policy in &policies {
            for kind in ["read", "search", "think"] {
                assert_eq!(
                    acp_permission_disposition(runtime_policy, &permission_request(kind, None)),
                    AcpPermissionDisposition::Allow
                );
            }
            for kind in ["edit", "delete", "move", "execute", "fetch", "other"] {
                assert_eq!(
                    acp_permission_disposition(runtime_policy, &permission_request(kind, None)),
                    AcpPermissionDisposition::Ask
                );
            }
        }
    }

    // TS: denies mutations through workspace symlinks that escape the writable roots
    #[test]
    fn denies_mutations_through_workspace_symlinks_that_escape_the_writable_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("existing.ts");
        std::fs::write(&outside_file, "outside").unwrap();
        if symlink_file(&outside_file, &workspace.path().join("linked-file.ts")).is_err()
            || symlink_dir(outside.path(), &workspace.path().join("linked-directory")).is_err()
        {
            // Windows without SeCreateSymbolicLinkPrivilege cannot create symlinks.
            return;
        }

        let real_policy = AcpRuntimePolicy {
            runtime_mode: "full-access".to_string(),
            cwd: Some(path_string(workspace.path())),
            approval_policy: Some(json!("never")),
            sandbox_policy: Some(json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
            })),
            workspace: None,
        };

        assert_eq!(
            acp_permission_disposition(
                &real_policy,
                &permission_request("edit", Some(json!([{ "path": "linked-file.ts" }]))),
            ),
            AcpPermissionDisposition::Deny
        );
        assert_eq!(
            acp_permission_disposition(
                &real_policy,
                &permission_request(
                    "edit",
                    Some(json!([{ "path": "linked-directory/new-file.ts" }])),
                ),
            ),
            AcpPermissionDisposition::Deny
        );
        assert_eq!(
            acp_permission_disposition(
                &real_policy,
                &permission_request(
                    "edit",
                    Some(json!([{ "path": "linked-directory/../escaped-file.ts" }])),
                ),
            ),
            AcpPermissionDisposition::Deny
        );
    }

    // TS: allows existing and new files beneath canonical writable roots
    #[test]
    fn allows_existing_and_new_files_beneath_canonical_writable_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace_link_parent = tempfile::tempdir().unwrap();
        let workspace_link = workspace_link_parent.path().join("workspace-link");
        std::fs::create_dir_all(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src").join("existing.ts"), "existing").unwrap();
        if symlink_dir(workspace.path(), &workspace_link).is_err() {
            // Windows without SeCreateSymbolicLinkPrivilege cannot create symlinks.
            return;
        }

        let real_policy = AcpRuntimePolicy {
            runtime_mode: "full-access".to_string(),
            cwd: Some(path_string(&workspace_link)),
            approval_policy: Some(json!("never")),
            sandbox_policy: Some(json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
            })),
            workspace: None,
        };

        assert_eq!(
            acp_permission_disposition(
                &real_policy,
                &permission_request("edit", Some(json!([{ "path": "src/existing.ts" }]))),
            ),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            acp_permission_disposition(
                &real_policy,
                &permission_request(
                    "edit",
                    Some(json!([{ "path": "src/generated/new-file.ts" }])),
                ),
            ),
            AcpPermissionDisposition::Allow
        );
    }

    // TS: applies runtime policy only to explicitly tagged MCP approval elicitations
    #[test]
    fn applies_runtime_policy_only_to_explicitly_tagged_mcp_approval_elicitations() {
        let cwd = path_string(&std::env::current_dir().unwrap());
        let full_access = runtime_policy("full-access", Some(cwd.clone()));
        let approval_required = runtime_policy("approval-required", Some(cwd.clone()));
        let tagged = json!({
            "sessionId": "session-1",
            "message": "Approve this request?",
            "mode": "form",
            "requestedSchema": { "type": "object", "properties": {} },
            "_meta": { "codex_approval_kind": "mcp_tool_call" },
        });

        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&full_access, &tagged, None),
            Some(AcpPermissionDisposition::Allow)
        );
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&approval_required, &tagged, None),
            Some(AcpPermissionDisposition::Ask)
        );
        let on_request = AcpRuntimePolicy {
            approval_policy: Some(json!("on-request")),
            ..full_access.clone()
        };
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&on_request, &tagged, None),
            Some(AcpPermissionDisposition::Ask)
        );
        let auto_accept = AcpRuntimePolicy {
            runtime_mode: "auto-accept-edits".to_string(),
            cwd: Some(cwd),
            approval_policy: Some(json!("never")),
            sandbox_policy: Some(json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
            })),
            workspace: None,
        };
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&auto_accept, &tagged, None),
            Some(AcpPermissionDisposition::Allow)
        );

        let mut untagged = tagged.clone();
        untagged.as_object_mut().unwrap().remove("_meta");
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(
                &full_access,
                &untagged,
                Some("mcp_tool_call_approval_exec-123"),
            ),
            Some(AcpPermissionDisposition::Allow)
        );
        let ordinary_form = json!({
            "sessionId": "session-1",
            "message": "Approve this request?",
            "mode": "form",
            "requestedSchema": { "type": "object", "properties": {} },
            "_meta": { "codex_approval_kind": "ordinary_form" },
        });
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&full_access, &ordinary_form, None),
            None
        );
        let url_mode = json!({
            "sessionId": "session-1",
            "message": "Authenticate",
            "mode": "url",
            "elicitationId": "elicitation-1",
            "url": "https://example.com/login",
            "_meta": { "codex_approval_kind": "mcp_tool_call" },
        });
        assert_eq!(
            acp_mcp_tool_approval_elicitation_disposition(&full_access, &url_mode, None),
            None
        );
    }

    // TS: asks in approval-required and auto-accept-edits, allows in auto and full access
    #[test]
    fn asks_in_approval_required_and_auto_accept_edits_allows_in_auto_and_full_access() {
        let cwd = path_string(
            &std::env::current_dir()
                .unwrap()
                .join("acp-client-policy-workspace"),
        );

        assert_eq!(
            acp_client_execute_disposition(&runtime_policy("approval-required", Some(cwd.clone()))),
            AcpPermissionDisposition::Ask
        );
        assert_eq!(
            acp_client_execute_disposition(&runtime_policy("auto-accept-edits", Some(cwd.clone()))),
            AcpPermissionDisposition::Ask
        );
        assert_eq!(
            acp_client_execute_disposition(&runtime_policy("auto", Some(cwd.clone()))),
            AcpPermissionDisposition::Allow
        );
        assert_eq!(
            acp_client_execute_disposition(&runtime_policy("full-access", Some(cwd))),
            AcpPermissionDisposition::Allow
        );
    }

    // TS: denies terminals under explicit read-only and workspace-write sandboxes
    #[test]
    fn denies_terminals_under_explicit_read_only_and_workspace_write_sandboxes() {
        let cwd = path_string(
            &std::env::current_dir()
                .unwrap()
                .join("acp-client-policy-workspace"),
        );
        for sandbox_policy in [
            json!({ "type": "readOnly" }),
            json!({ "type": "workspaceWrite", "writableRoots": [], "networkAccess": false }),
        ] {
            let policy = AcpRuntimePolicy {
                runtime_mode: "full-access".to_string(),
                cwd: Some(cwd.clone()),
                approval_policy: Some(json!("never")),
                sandbox_policy: Some(sandbox_policy),
                workspace: None,
            };
            assert_eq!(
                acp_client_execute_disposition(&policy),
                AcpPermissionDisposition::Deny
            );
        }
    }

    // TS: grants terminals only from execute approvals, never from any other approved kind
    #[test]
    fn grants_terminals_only_from_execute_approvals_never_from_any_other_approved_kind() {
        let mut grants = make_acp_client_policy_grants();
        for tool_kind in ["read", "edit", "switch_mode", "other", "unknown", "browse"] {
            grants.record_approval(&AcpApprovalGrantInput {
                tool_kind: tool_kind.to_string(),
                scope: "session".to_string(),
                turn_key: "turn-1".to_string(),
            });
        }
        assert!(!grants.allows_execute(Some("turn-1")));
        grants.record_approval(&AcpApprovalGrantInput {
            tool_kind: "execute".to_string(),
            scope: "turn".to_string(),
            turn_key: "turn-1".to_string(),
        });
        assert!(grants.allows_execute(Some("turn-1")));
        assert!(!grants.allows_execute(Some("turn-2")));
        assert!(!grants.allows_execute(None));
    }

    // TS: keeps accept-for-session command grants across turns
    #[test]
    fn keeps_accept_for_session_command_grants_across_turns() {
        let mut grants = make_acp_client_policy_grants();
        grants.record_approval(&AcpApprovalGrantInput {
            tool_kind: "execute".to_string(),
            scope: "session".to_string(),
            turn_key: "turn-1".to_string(),
        });
        assert!(grants.allows_execute(Some("turn-9")));
        assert!(grants.allows_execute(None));
    }

    // TS: drops a turn's command grant when a later turn approves one
    #[test]
    fn drops_a_turns_command_grant_when_a_later_turn_approves_one() {
        let mut grants = make_acp_client_policy_grants();
        grants.record_approval(&AcpApprovalGrantInput {
            tool_kind: "execute".to_string(),
            scope: "turn".to_string(),
            turn_key: "turn-1".to_string(),
        });
        grants.record_approval(&AcpApprovalGrantInput {
            tool_kind: "execute".to_string(),
            scope: "turn".to_string(),
            turn_key: "turn-2".to_string(),
        });
        assert!(!grants.allows_execute(Some("turn-1")));
        assert!(grants.allows_execute(Some("turn-2")));
    }
}
