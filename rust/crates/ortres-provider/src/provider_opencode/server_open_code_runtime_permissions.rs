#![allow(dead_code)]

//! Port of the `packages/provider-opencode/src/server/adapter.ts` permissions
//! group (`openCodePermissionRequestKind` lines 618–650,
//! `OPENCODE_ALWAYS_ALLOWED_PERMISSIONS`/`OPENCODE_RESTRICTED_PERMISSIONS`
//! lines 652–671, `openCodePermissionRules` lines 678–690,
//! `openCodePolicyPermissionRules` lines 692–795, `permissionRuleEquals`
//! lines 797–806, `openCodeChildPermissionRules` lines 812–830, and the
//! `applyPermissionRules` decision at line 3561). Slice 22 of #1432 (C8).
//! Runtime policies are JSON values (the `ProviderAdapterV2RuntimePolicy`
//! contract type is not generated for this crate yet).

use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::provider_opencode::server_open_code_runtime::OpenCodePermissionReply;
use crate::provider_opencode::server_open_code_runtime::to_open_code_permission_reply;

/// `OpenCodePermissionRequestKind` (lines 613–616).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodePermissionRequestKind {
    Command,
    FileRead,
    FileChange,
}

impl OpenCodePermissionRequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::FileRead => "file-read",
            Self::FileChange => "file-change",
        }
    }
}

/// `openCodePermissionRequestKind` (lines 618–650).
pub fn open_code_permission_request_kind(
    permission: &str,
    tool_name: Option<&str>,
) -> OpenCodePermissionRequestKind {
    let normalized = permission.to_lowercase();
    let normalized_tool = tool_name.unwrap_or("").to_lowercase();
    let is_file_change = |name: &str| matches!(name, "edit" | "write" | "patch" | "apply_patch");
    if is_file_change(&normalized) || is_file_change(&normalized_tool) {
        return OpenCodePermissionRequestKind::FileChange;
    }
    if matches!(
        normalized.as_str(),
        "read" | "glob" | "grep" | "lsp" | "external_directory"
    ) || normalized_tool == "read"
        || normalized_tool.contains("glob")
        || normalized_tool.contains("grep")
        || normalized_tool.contains("search")
    {
        return OpenCodePermissionRequestKind::FileRead;
    }
    OpenCodePermissionRequestKind::Command
}

/// `OPENCODE_ALWAYS_ALLOWED_PERMISSIONS` (lines 652–661).
pub const OPENCODE_ALWAYS_ALLOWED_PERMISSIONS: &[&str] = &[
    "question",
    "read",
    "glob",
    "grep",
    "lsp",
    "todowrite",
    "task",
    "skill",
];

/// `OPENCODE_RESTRICTED_PERMISSIONS` (lines 663–671).
pub const OPENCODE_RESTRICTED_PERMISSIONS: &[&str] = &[
    "bash",
    "edit",
    "webfetch",
    "websearch",
    "codesearch",
    "external_directory",
    "doom_loop",
];

/// `PermissionRuleset[number]` (`{permission, pattern, action}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRule {
    pub permission: String,
    pub pattern: String,
    pub action: String,
}

impl PermissionRule {
    pub fn new(permission: &str, pattern: &str, action: &str) -> Self {
        Self {
            permission: permission.to_string(),
            pattern: pattern.to_string(),
            action: action.to_string(),
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "permission": self.permission,
            "pattern": self.pattern,
            "action": self.action,
        })
    }
}

fn record_value<'a>(object: &'a Value, key: &str) -> Option<&'a Value> {
    object.get(key)
}

fn record_string<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn non_empty_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !js_trim(text).is_empty())
}

/// `openCodePolicyPermissionRules` (lines 692–795).
///
/// OpenCode has no OS sandbox; permission rules must enforce non-interactive policies too.
pub fn open_code_policy_permission_rules(runtime_policy: &Value) -> Vec<PermissionRule> {
    let sandbox_policy = record_value(runtime_policy, "sandboxPolicy")
        .cloned()
        .unwrap_or(Value::Null);
    let sandbox_type = record_string(&sandbox_policy, "type");
    let raw_approval_policy = runtime_policy.get("approvalPolicy");
    let approval_policy = non_empty_string(raw_approval_policy);
    let requires_approval = match &approval_policy {
        None => {
            raw_approval_policy.is_some_and(|value| value.is_object())
                || runtime_policy.get("runtimeMode").and_then(Value::as_str) != Some("full-access")
        }
        Some(policy) => policy != "never",
    };
    let externally_sandboxed = sandbox_type == Some("externalSandbox");
    let danger_full_access = sandbox_type == Some("dangerFullAccess");
    let implicit_full_access = sandbox_type.is_none()
        && runtime_policy.get("runtimeMode").and_then(Value::as_str) == Some("full-access");

    if !requires_approval && (externally_sandboxed || danger_full_access || implicit_full_access) {
        // Task children copy only external_directory and deny rules before their first tool call.
        return vec![
            PermissionRule::new("*", "*", "allow"),
            PermissionRule::new("external_directory", "*", "allow"),
        ];
    }

    // Children initially inherit only denies; seed them before overrides to protect the policy-install gap.
    let mut rules: Vec<PermissionRule> = vec![PermissionRule::new("*", "*", "deny")];
    for permission in OPENCODE_RESTRICTED_PERMISSIONS {
        rules.push(PermissionRule::new(permission, "*", "deny"));
    }

    if requires_approval {
        rules.push(PermissionRule::new("*", "*", "ask"));
        for permission in OPENCODE_RESTRICTED_PERMISSIONS {
            rules.push(PermissionRule::new(permission, "*", "ask"));
        }
    }

    for permission in OPENCODE_ALWAYS_ALLOWED_PERMISSIONS {
        rules.push(PermissionRule::new(permission, "*", "allow"));
    }

    let env_read_action = if requires_approval { "ask" } else { "deny" };
    rules.push(PermissionRule::new("read", "*.env", env_read_action));
    rules.push(PermissionRule::new("read", "*.env.*", env_read_action));
    rules.push(PermissionRule::new("read", "*.env.example", "allow"));

    let workspace_writable = sandbox_type == Some("workspaceWrite");
    if runtime_policy.get("runtimeMode").and_then(Value::as_str) == Some("auto-accept-edits")
        || (!requires_approval && workspace_writable)
    {
        rules.push(PermissionRule::new("edit", "*", "allow"));
    }

    if !requires_approval
        && record_value(&sandbox_policy, "networkAccess") == Some(&Value::Bool(true))
    {
        for permission in ["webfetch", "websearch", "codesearch"] {
            rules.push(PermissionRule::new(permission, "*", "allow"));
        }
    }

    if !requires_approval && sandbox_type == Some("readOnly") {
        let access = record_value(&sandbox_policy, "access")
            .cloned()
            .unwrap_or(Value::Null);
        if record_string(&access, "type") == Some("fullAccess") {
            rules.push(PermissionRule::new("external_directory", "*", "allow"));
        }
    }

    if !requires_approval
        && workspace_writable
        && let Some(Value::Array(writable_roots)) = record_value(&sandbox_policy, "writableRoots")
    {
        for root in writable_roots.iter().filter_map(Value::as_str) {
            if !js_trim(root).is_empty() {
                rules.push(PermissionRule::new(
                    "external_directory",
                    &format!("{}/*", root.strip_suffix('/').unwrap_or(root)),
                    "allow",
                ));
            }
        }
    }

    // The thread's other folders count as workspace; `edit` still decides whether writes ask.
    if let Some(Value::Array(extra_roots)) =
        record_value(runtime_policy, "workspace").and_then(|workspace| workspace.get("extraRoots"))
    {
        for root in extra_roots.iter().filter_map(Value::as_str) {
            // A glob character in the path would allow sibling folders, so such a root keeps asking.
            if root.contains('*') || root.contains('?') {
                continue;
            }
            rules.push(PermissionRule::new(
                "external_directory",
                &format!("{}/*", root.strip_suffix('/').unwrap_or(root)),
                "allow",
            ));
        }
    }

    rules
}

/// `openCodePermissionRules` (lines 678–690).
///
/// `mcp_server_name` is this thread's T3 MCP server: threads sharing a server and directory see each
/// other's, so others are denied and this one keeps the policy's default action.
pub fn open_code_permission_rules(
    runtime_policy: &Value,
    mcp_server_name: Option<&str>,
) -> Vec<PermissionRule> {
    let rules = open_code_policy_permission_rules(runtime_policy);
    let Some(mcp_server_name) = mcp_server_name else {
        return rules;
    };
    let fallback_action = rules
        .iter()
        .rev()
        .find(|rule| rule.permission == "*" && rule.pattern == "*")
        .map(|rule| rule.action.clone())
        .unwrap_or_else(|| "ask".to_string());
    let mut with_mcp = rules;
    with_mcp.push(PermissionRule::new("t3-code-*", "*", "deny"));
    with_mcp.push(PermissionRule::new(
        &format!("{mcp_server_name}_*"),
        "*",
        &fallback_action,
    ));
    with_mcp
}

/// `permissionRuleEquals` (lines 797–806).
pub fn permission_rule_equals(left: &PermissionRule, right: &PermissionRule) -> bool {
    left.permission == right.permission
        && left.pattern == right.pattern
        && left.action == right.action
}

/// `openCodeChildPermissionRules` (lines 812–830).
///
/// Children inherit only deny/external-directory rules; restore parent policy while retaining agent restrictions.
/// `previous_parent_rules` are the parent rules already written into `child_rules`.
pub fn open_code_child_permission_rules(
    runtime_policy: &Value,
    child_rules: &[PermissionRule],
    previous_parent_rules: &[PermissionRule],
    mcp_server_name: Option<&str>,
) -> Vec<PermissionRule> {
    let parent_rules = open_code_permission_rules(runtime_policy, mcp_server_name);
    let mut inherited: Vec<PermissionRule> = parent_rules
        .iter()
        .filter(|rule| rule.permission == "external_directory" || rule.action == "deny")
        .cloned()
        .collect();
    inherited.extend(previous_parent_rules.iter().cloned());
    let child_specific: Vec<PermissionRule> = child_rules
        .iter()
        .filter(|child| {
            !inherited
                .iter()
                .any(|inherited| permission_rule_equals(child, inherited))
        })
        .cloned()
        .collect();
    let mut result = parent_rules;
    result.extend(child_specific);
    result
}

/// `applyPermissionRules` decision (line 3561): a session's rules are only
/// re-applied when the computed set differs from what is installed.
pub fn permission_rules_changed(current: &[PermissionRule], next: &[PermissionRule]) -> bool {
    current.len() != next.len()
        || current
            .iter()
            .zip(next.iter())
            .any(|(left, right)| !permission_rule_equals(left, right))
}

/// Effective action for a permission under a ruleset (adapter test helper):
/// last matching rule wins; unmatched defaults to `ask`.
pub fn permission_action(rules: &[PermissionRule], permission: &str) -> String {
    rules
        .iter()
        .rev()
        .find(|rule| rule.permission == permission || rule.permission == "*")
        .map(|rule| rule.action.clone())
        .unwrap_or_else(|| "ask".to_string())
}

/// Path-aware effective action: the last rule whose pattern matches decides
/// (`*` matches anything; `prefix/*` matches under `prefix/`).
pub fn permission_action_for_path(
    rules: &[PermissionRule],
    permission: &str,
    path: &str,
) -> String {
    rules
        .iter()
        .rev()
        .find(|rule| {
            (rule.permission == permission || rule.permission == "*")
                && (rule.pattern == "*"
                    || rule
                        .pattern
                        .strip_suffix("/*")
                        .is_some_and(|prefix| path.starts_with(prefix)))
        })
        .map(|rule| rule.action.clone())
        .unwrap_or_else(|| "ask".to_string())
}

/// Permission reply passthrough (adapter line 4460): decision → SDK reply.
pub fn permission_reply(decision: &str) -> OpenCodePermissionReply {
    to_open_code_permission_reply(decision)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(mode: &str) -> Value {
        json!({"runtimeMode": mode})
    }

    fn action(rules: &[PermissionRule], permission: &str) -> String {
        permission_action(rules, permission)
    }

    // TS: openCodePermissionRequestKind (adapter lines 618-650).
    #[test]
    fn request_kind_classification() {
        assert_eq!(
            open_code_permission_request_kind("edit", None),
            OpenCodePermissionRequestKind::FileChange
        );
        assert_eq!(
            open_code_permission_request_kind("bash", Some("write")),
            OpenCodePermissionRequestKind::FileChange
        );
        assert_eq!(
            open_code_permission_request_kind("apply_patch", None),
            OpenCodePermissionRequestKind::FileChange
        );
        assert_eq!(
            open_code_permission_request_kind("read", None),
            OpenCodePermissionRequestKind::FileRead
        );
        assert_eq!(
            open_code_permission_request_kind("bash", Some("search_files")),
            OpenCodePermissionRequestKind::FileRead
        );
        assert_eq!(
            open_code_permission_request_kind("bash", Some("grep_repo")),
            OpenCodePermissionRequestKind::FileRead
        );
        assert_eq!(
            open_code_permission_request_kind("external_directory", None),
            OpenCodePermissionRequestKind::FileRead
        );
        assert_eq!(
            open_code_permission_request_kind("bash", None),
            OpenCodePermissionRequestKind::Command
        );
        assert_eq!(
            open_code_permission_request_kind("EDIT", None),
            OpenCodePermissionRequestKind::FileChange
        );
    }

    // TS: approval-required rules (adapter.test.ts lines 5047-5054).
    #[test]
    fn approval_required_rules() {
        let rules = open_code_permission_rules(&policy("approval-required"), None);
        assert_eq!(action(&rules, "bash"), "ask");
        assert_eq!(action(&rules, "edit"), "ask");
        assert_eq!(action(&rules, "webfetch"), "ask");
        assert_eq!(action(&rules, "read"), "allow");
        assert_eq!(action(&rules, "task"), "allow");
        assert_eq!(action(&rules, "question"), "allow");
    }

    // TS: auto-accept-edits allows edit but still asks for bash (lines 5055-5063).
    #[test]
    fn auto_accept_edits_rules() {
        let rules = open_code_permission_rules(&policy("auto-accept-edits"), None);
        assert_eq!(action(&rules, "edit"), "allow");
        assert_eq!(action(&rules, "bash"), "ask");
        assert_eq!(action(&rules, "webfetch"), "ask");
    }

    // TS: full-access allows everything (implicit full access branch).
    #[test]
    fn full_access_rules() {
        let rules = open_code_permission_rules(&policy("full-access"), None);
        assert_eq!(rules.len(), 2);
        assert_eq!(action(&rules, "bash"), "allow");
        assert_eq!(action(&rules, "edit"), "allow");
        assert_eq!(action(&rules, "external_directory"), "allow");
    }

    // TS: granular approval policy object requires approval (lines 5070-5076).
    #[test]
    fn granular_approval_policy_requires_approval() {
        let granular = json!({
            "runtimeMode": "full-access",
            "approvalPolicy": {"type": "granular", "rules": []},
        });
        let rules = open_code_permission_rules(&granular, None);
        assert_eq!(action(&rules, "bash"), "ask");
        let never = json!({"runtimeMode": "full-access", "approvalPolicy": "never"});
        let rules = open_code_permission_rules(&never, None);
        assert_eq!(action(&rules, "bash"), "allow");
    }

    // TS: MCP server scoping deny-others/keep-own (lines 678-690).
    #[test]
    fn mcp_server_scoping() {
        let rules = open_code_permission_rules(&policy("approval-required"), Some("t3-code-abc"));
        assert!(
            rules
                .iter()
                .any(|rule| rule.permission == "t3-code-*" && rule.action == "deny")
        );
        let own = rules
            .iter()
            .find(|rule| rule.permission == "t3-code-abc_*")
            .expect("own rule");
        assert_eq!(own.action, "ask", "keeps the policy fallback action");
        let unrestricted = open_code_permission_rules(&policy("full-access"), Some("t3-code-abc"));
        let own = unrestricted
            .iter()
            .find(|rule| rule.permission == "t3-code-abc_*")
            .expect("own rule");
        assert_eq!(own.action, "allow");
    }

    // TS: readOnly + workspaceWrite sandbox branches (lines 761-781).
    #[test]
    fn sandbox_branches() {
        let read_only = json!({
            "runtimeMode": "approval-required",
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "readOnly", "access": {"type": "fullAccess"}},
        });
        let rules = open_code_permission_rules(&read_only, None);
        assert_eq!(action(&rules, "external_directory"), "allow");

        let workspace_write = json!({
            "runtimeMode": "approval-required",
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "workspaceWrite", "writableRoots": ["/ws/a/", ""]},
        });
        let rules = open_code_permission_rules(&workspace_write, None);
        assert_eq!(action(&rules, "edit"), "allow");
        assert!(rules.iter().any(|rule| rule.pattern == "/ws/a/*"));
        assert!(!rules.iter().any(|rule| rule.pattern == "/*"));

        let network = json!({
            "runtimeMode": "approval-required",
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "externalSandbox", "networkAccess": true},
        });
        let rules = open_code_permission_rules(&network, None);
        assert_eq!(action(&rules, "webfetch"), "allow");
        assert_eq!(
            action(&rules, "bash"),
            "allow",
            "externally sandboxed full access"
        );
    }

    // TS: extra workspace roots allow external dirs; glob roots keep asking (lines 783-791).
    #[test]
    fn extra_workspace_roots() {
        let multi = json!({
            "runtimeMode": "approval-required",
            "workspace": {"extraRoots": ["/other/", "/glob*path"]},
        });
        let rules = open_code_permission_rules(&multi, None);
        assert!(rules.iter().any(|rule| rule.pattern == "/other/*"));
        assert!(!rules.iter().any(|rule| rule.pattern.contains("glob*path")));
        assert_eq!(
            permission_action_for_path(&rules, "external_directory", "/other/file.txt"),
            "allow"
        );
        assert_eq!(
            permission_action_for_path(&rules, "external_directory", "/globpath/file.txt"),
            "ask",
            "glob root still asks via fallback"
        );
    }

    // TS: .env read protection (lines 742-746).
    #[test]
    fn env_file_protection() {
        let rules = open_code_permission_rules(&policy("approval-required"), None);
        assert!(rules.iter().any(|rule| rule.permission == "read"
            && rule.pattern == "*.env"
            && rule.action == "ask"));
        assert!(
            rules
                .iter()
                .any(|rule| rule.pattern == "*.env.example" && rule.action == "allow")
        );
        let never = json!({"runtimeMode": "approval-required", "approvalPolicy": "never", "sandboxPolicy": {"type": "workspaceWrite"}});
        let rules = open_code_permission_rules(&never, None);
        assert!(
            rules
                .iter()
                .any(|rule| rule.pattern == "*.env" && rule.action == "deny")
        );
    }

    // TS: child rules inherit denies + external_directory only (lines 812-830).
    #[test]
    fn child_rules_inheritance() {
        let policy_value = policy("approval-required");
        let child_specific = vec![
            PermissionRule::new("task", "*", "ask"),
            PermissionRule::new("bash", "*", "deny"),
        ];
        let rules = open_code_child_permission_rules(&policy_value, &child_specific, &[], None);
        // Parent deny/task-allow restored; child-specific bash deny deduped against inherited deny.
        assert_eq!(
            action(&rules, "task"),
            "ask",
            "child-specific wins over inherited allow"
        );
        assert_eq!(action(&rules, "read"), "allow");
        // Inherited deny for bash is deduped (not duplicated).
        let bash_denies = rules
            .iter()
            .filter(|rule| rule.permission == "bash" && rule.action == "deny")
            .count();
        assert_eq!(bash_denies, 1);
    }

    // TS: permissionRuleEquals + change detection (lines 797-806, 3561).
    #[test]
    fn rule_equality_and_change_detection() {
        let a = PermissionRule::new("bash", "*", "ask");
        assert!(permission_rule_equals(
            &a,
            &PermissionRule::new("bash", "*", "ask")
        ));
        assert!(!permission_rule_equals(
            &a,
            &PermissionRule::new("bash", "*", "deny")
        ));
        assert!(!permission_rules_changed(
            std::slice::from_ref(&a),
            std::slice::from_ref(&a)
        ));
        assert!(permission_rules_changed(
            std::slice::from_ref(&a),
            &[PermissionRule::new("bash", "*", "deny")]
        ));
        assert!(permission_rules_changed(&[], std::slice::from_ref(&a)));
    }

    // TS: permissionReply mapping (adapter line 4460).
    #[test]
    fn permission_reply_mapping() {
        assert_eq!(permission_reply("accept").as_str(), "once");
        assert_eq!(permission_reply("acceptForSession").as_str(), "always");
        assert_eq!(permission_reply("decline").as_str(), "reject");
        assert_eq!(permission_reply("cancel").as_str(), "reject");
    }

    fn runtime_policy(runtime_mode: &str, overrides: Value) -> Value {
        let mut policy = json!({
            "runtimeMode": runtime_mode,
            "interactionMode": "default",
            "cwd": null,
        });
        for (key, value) in overrides.as_object().unwrap() {
            policy[key] = value.clone();
        }
        policy
    }

    fn rules(runtime_mode: &str, overrides: Value) -> Vec<PermissionRule> {
        open_code_permission_rules(&runtime_policy(runtime_mode, overrides), None)
    }

    fn copied_to_task_children(rules: &[PermissionRule]) -> Vec<PermissionRule> {
        rules
            .iter()
            .filter(|rule| rule.permission == "external_directory" || rule.action == "deny")
            .cloned()
            .collect()
    }

    fn assert_actions(rules: &[PermissionRule], expected: &[(&str, &str)]) {
        for (permission, wanted) in expected {
            assert_eq!(action(rules, permission), *wanted, "{permission}");
        }
    }

    // adapter.test.ts:5132
    #[test]
    fn maps_runtime_modes_to_safe_open_code_permission_rules() {
        let approval_required = rules("approval-required", json!({}));
        assert_actions(
            &approval_required,
            &[
                ("read", "allow"),
                ("edit", "ask"),
                ("bash", "ask"),
                ("doom_loop", "ask"),
                ("unknown_plugin_tool", "ask"),
                ("question", "allow"),
            ],
        );
        assert_actions(
            &rules("auto-accept-edits", json!({})),
            &[("edit", "allow"), ("bash", "ask")],
        );

        let full_access = rules("full-access", json!({}));
        assert_actions(&full_access, &[("bash", "allow"), ("edit", "allow")]);
        assert_actions(
            &copied_to_task_children(&full_access),
            &[("external_directory", "allow")],
        );

        assert_actions(
            &rules(
                "full-access",
                json!({ "approvalPolicy": { "granular": { "request_permissions": true } } }),
            ),
            &[("bash", "ask"), ("read", "allow")],
        );
        assert_actions(
            &rules(
                "approval-required",
                json!({ "sandboxPolicy": {
                    "type": "workspaceWrite",
                    "writableRoots": ["/tmp/opencode-workspace"],
                    "networkAccess": false,
                } }),
            ),
            &[("edit", "ask")],
        );

        // A multi-folder thread reaches its other folders, and edits there still ask.
        let multi_folder = rules(
            "approval-required",
            json!({ "workspace": {
                "folders": [],
                "extraRoots": ["/repos/api/", "/repos/api?", "/repos/a*"],
            } }),
        );
        // A root with a glob character would also match its siblings, so it keeps asking.
        let allowed_roots: Vec<&str> = multi_folder
            .iter()
            .filter(|rule| rule.permission == "external_directory" && rule.action == "allow")
            .map(|rule| rule.pattern.as_str())
            .collect();
        assert_eq!(allowed_roots, ["/repos/api/*"]);
        assert_actions(&multi_folder, &[("edit", "ask")]);
        let api_root = PermissionRule::new("external_directory", "/repos/api/*", "allow");
        assert!(!approval_required.contains(&api_root));
    }

    // adapter.test.ts:5201
    #[test]
    fn enforces_non_interactive_sandbox_policy_through_open_code_permissions() {
        assert_actions(
            &rules(
                "full-access",
                json!({ "approvalPolicy": "never", "sandboxPolicy": {
                    "type": "readOnly",
                    "access": { "type": "fullAccess" },
                    "networkAccess": false,
                } }),
            ),
            &[
                ("read", "allow"),
                ("edit", "deny"),
                ("bash", "deny"),
                ("webfetch", "deny"),
                ("doom_loop", "deny"),
                ("unknown_plugin_tool", "deny"),
                ("external_directory", "allow"),
            ],
        );
        let workspace_write = rules(
            "auto-accept-edits",
            json!({ "approvalPolicy": "never", "sandboxPolicy": {
                "type": "workspaceWrite",
                "writableRoots": ["/tmp/opencode-workspace"],
                "networkAccess": true,
            } }),
        );
        assert_actions(
            &workspace_write,
            &[("edit", "allow"), ("bash", "deny"), ("webfetch", "allow")],
        );
        assert!(workspace_write.contains(&PermissionRule::new(
            "external_directory",
            "/tmp/opencode-workspace/*",
            "allow"
        )));
    }

    // adapter.test.ts:5240
    #[test]
    fn preserves_open_codes_recursion_guard_on_task_created_child_sessions() {
        let full_access = runtime_policy("full-access", json!({}));
        let approval_required = runtime_policy("approval-required", json!({}));
        let no_task = PermissionRule::new("task", "*", "deny");
        let full_access_child = open_code_child_permission_rules(
            &full_access,
            std::slice::from_ref(&no_task),
            &[],
            None,
        );
        assert_actions(
            &full_access_child,
            &[("read", "allow"), ("bash", "allow"), ("task", "deny")],
        );

        let mut initial =
            copied_to_task_children(&open_code_permission_rules(&approval_required, None));
        assert_actions(
            &initial,
            &[
                ("bash", "deny"),
                ("edit", "deny"),
                ("unknown_plugin_tool", "deny"),
            ],
        );
        initial.push(no_task);
        assert_actions(
            &open_code_child_permission_rules(&approval_required, &initial, &[], None),
            &[("bash", "ask"), ("task", "deny")],
        );
        assert_actions(
            &open_code_child_permission_rules(
                &approval_required,
                &full_access_child,
                &open_code_permission_rules(&full_access, None),
                None,
            ),
            &[("bash", "ask"), ("task", "deny")],
        );
    }

    #[test]
    fn a_root_loses_one_trailing_slash_and_a_blank_policy_is_no_policy() {
        let roots = rules(
            "approval-required",
            json!({ "workspace": { "extraRoots": ["/repos/api//"] } }),
        );
        assert!(roots.contains(&PermissionRule::new(
            "external_directory",
            "/repos/api//*",
            "allow"
        )));
        assert_actions(
            &rules("full-access", json!({ "approvalPolicy": " " })),
            &[("bash", "allow")],
        );
    }
}
