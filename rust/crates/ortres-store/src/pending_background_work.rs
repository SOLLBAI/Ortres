use serde_json::{Map, Value};

use crate::background_task_goal::normalize_background_task;
use crate::payload_scalars::{js_trim, positive_int};
use crate::provider_thread_payload::ShellProviderThread;
use crate::shell_turn_item::{ShellTurnItem, ShellTurnItemDetail};

#[derive(Debug, Clone, PartialEq)]
pub struct PendingTurnItem {
    pub item: ShellTurnItem,
    /// `owning_provider_instance_id` of the row (O31).
    pub owning_provider_instance_id: Option<String>,
}

pub struct PendingWorkInput<'a> {
    /// `None` when there is no latest run (or its shell status is `idle`).
    pub latest_run_status: Option<&'a str>,
    pub has_active_run: bool,
    pub active_provider_thread_id: Option<&'a str>,
    pub provider_threads: &'a [ShellProviderThread],
    pub turn_items: &'a [PendingTurnItem],
    /// The thread's `pullRequests` links, as JSON objects.
    pub pull_requests: &'a [Value],
}

/// Ordered map that keeps first position on insert of existing id,
// like JS Map.set keeping first position? Actually JS Map.set of existing keeps position,
// but step 6 says PR watch tasks replace in place. So we need two behaviors:
// - for provider+turn items: if exists, skip (keep first position)
// - for PR watches: replace in place.
// The simplest is to keep Vec order + HashMap index, and for replace we update in place.
struct OrderedMap {
    // Vec of values in order
    order: Vec<Value>,
    // map taskId -> index in order
    index: std::collections::HashMap<String, usize>,
}

impl OrderedMap {
    fn new() -> Self {
        Self {
            order: Vec::new(),
            index: std::collections::HashMap::new(),
        }
    }

    fn contains(&self, task_id: &str) -> bool {
        self.index.contains_key(task_id)
    }

    // Insert if not exists, keeping first position. Returns true if inserted.
    // For provider tasks, we need to build the normalized task Value with proper description trimming etc before calling,
    // but this method deals with already-built Value. It extracts taskId inside.
    fn insert_if_absent(&mut self, task_id: &str, value: Value) -> bool {
        if self.index.contains_key(task_id) {
            return false;
        }
        let idx = self.order.len();
        self.order.push(value);
        self.index.insert(task_id.to_owned(), idx);
        true
    }

    // Set semantics: insert new at end, or replace in place if exists (keeping position).
    fn set(&mut self, task_id: &str, value: Value) {
        if let Some(&idx) = self.index.get(task_id) {
            self.order[idx] = value;
        } else {
            let idx = self.order.len();
            self.order.push(value);
            self.index.insert(task_id.to_owned(), idx);
        }
    }
}

fn is_settled_for_background_wait(status: &str) -> bool {
    matches!(
        status,
        "cancelled" | "completed" | "failed" | "interrupted" | "waiting"
    )
}

fn is_work_active(status: &str) -> bool {
    matches!(status, "pending" | "running" | "waiting")
}

fn is_persistent_dynamic_tool_input(input: &Value) -> bool {
    if let Value::Object(map) = input
        && let Some(Value::Bool(true)) = map.get("persistent")
    {
        return true;
    }
    false
}

fn description_from_turn_item(item: &ShellTurnItem) -> Option<String> {
    if let Some(title) = &item.title {
        let trimmed = js_trim(title);
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    match &item.detail {
        ShellTurnItemDetail::Command { input, .. } => {
            let trimmed = js_trim(input);
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        ShellTurnItemDetail::DynamicTool {
            tool_name: Some(name),
            ..
        } => {
            let trimmed = js_trim(name);
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        ShellTurnItemDetail::Subagent { prompt, .. } => {
            let trimmed = js_trim(prompt);
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        _ => {}
    }
    None
}

fn pending_task_from_turn_item(task_id: &str, pending: &PendingTurnItem) -> Value {
    let description = description_from_turn_item(&pending.item);
    let mut map = Map::new();
    map.insert("taskId".to_owned(), Value::String(task_id.to_owned()));
    if let Some(desc) = description {
        map.insert("description".to_owned(), Value::String(desc));
    }
    match &pending.item.detail {
        ShellTurnItemDetail::Subagent {
            child_thread_id, ..
        } => {
            map.insert("kind".to_owned(), Value::String("subagent".to_owned()));
            if let Some(owning) = &pending.owning_provider_instance_id {
                map.insert(
                    "providerInstanceId".to_owned(),
                    Value::String(owning.clone()),
                );
            }
            if let Some(child_id) = child_thread_id {
                map.insert("childThreadId".to_owned(), Value::String(child_id.clone()));
            }
        }
        ShellTurnItemDetail::Command { monitor, .. } => {
            let kind = if *monitor { "monitor" } else { "command" };
            map.insert("kind".to_owned(), Value::String(kind.to_owned()));
        }
        _ => {
            map.insert(
                "kind".to_owned(),
                Value::String("background_task".to_owned()),
            );
        }
    }
    Value::Object(map)
}

fn native_task_id_from_turn_item(item: &ShellTurnItem) -> String {
    if let Some(native) = &item.native_id
        && !native.is_empty()
    {
        return native.clone();
    }
    item.id.clone()
}

fn pull_request_watch_tasks(pull_requests: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for link in pull_requests {
        let obj = match link.as_object() {
            Some(o) => o,
            None => continue,
        };
        // skip links without a watch key
        let watch = match obj.get("watch") {
            Some(w) => w,
            None => continue,
        };
        // skip source == stack-dismissed
        if let Some(Value::String(source)) = obj.get("source")
            && source == "stack-dismissed"
        {
            continue;
        }
        let host = match obj.get("host").and_then(|v| v.as_str()) {
            Some(h) => h,
            None => continue,
        };
        let repository = match obj.get("repository").and_then(|v| v.as_str()) {
            Some(r) => r,
            None => continue,
        };
        let number = match obj.get("number").and_then(positive_int) {
            Some(n) => n as u64,
            None => continue,
        };

        let task_id = format!(
            "pull-request-watch:{}/{}#{}",
            host.to_lowercase(),
            repository.to_lowercase(),
            number
        );
        let description = format!("Watching pull request #{number}");

        // awaited logic: true unless checksPending === false and until != "merged" and snapshot.state != "merged"
        let awaited = {
            let checks_pending = watch
                .as_object()
                .and_then(|w| w.get("checksPending"))
                .and_then(|v| v.as_bool());
            let until_is_merged = watch
                .as_object()
                .and_then(|w| w.get("until"))
                .and_then(|v| v.as_str())
                == Some("merged");
            let snapshot_state_merged = obj
                .get("snapshot")
                .and_then(|s| s.as_object())
                .and_then(|s| s.get("state"))
                .and_then(|v| v.as_str())
                == Some("merged");
            !(checks_pending == Some(false) && !until_is_merged && !snapshot_state_merged)
        };

        let mut map = Map::new();
        map.insert("taskId".to_owned(), Value::String(task_id));
        map.insert("description".to_owned(), Value::String(description));
        map.insert("kind".to_owned(), Value::String("monitor".to_owned()));
        if awaited {
            map.insert("awaited".to_owned(), Value::Bool(true));
        }
        out.push(Value::Object(map));
    }
    out
}

/// Each task is a JSON object in the wire key order (see Rules).
pub fn derive_pending_background_work(input: &PendingWorkInput) -> Vec<Value> {
    // 1. has_active_run → []
    if input.has_active_run {
        return Vec::new();
    }
    // 2. latest_run_status None → only PR watch tasks
    let Some(latest_status) = input.latest_run_status else {
        let pr_tasks = pull_request_watch_tasks(input.pull_requests);
        // normalize through background_task_goal
        let mut normalized = Vec::with_capacity(pr_tasks.len());
        for t in pr_tasks {
            if let Some(n) = normalize_background_task(&t) {
                normalized.push(n);
            }
        }
        return normalized;
    };
    // 3. status not in settled set → []
    if !is_settled_for_background_wait(latest_status) {
        return Vec::new();
    }

    let mut by_task_id = OrderedMap::new();

    // 4. provider threads
    let provider_threads: Vec<&ShellProviderThread> =
        if let Some(active_id) = input.active_provider_thread_id {
            input
                .provider_threads
                .iter()
                .filter(|pt| pt.id == active_id)
                .collect()
        } else {
            input.provider_threads.iter().collect()
        };

    for provider_thread in provider_threads {
        for task_value in &provider_thread.pending_background_tasks {
            let task_obj = match task_value.as_object() {
                Some(o) => o,
                None => continue,
            };
            let task_id = match task_obj.get("taskId").and_then(|v| v.as_str()) {
                Some(id) if !id.is_empty() => id,
                _ => continue,
            };
            if by_task_id.contains(task_id) {
                continue;
            }
            // Build new task with providerInstanceId replaced when kind subagent, and description trimmed/dropped
            let kind = task_obj
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("background_task");
            let mut new_map = task_obj.clone();

            if kind == "subagent" {
                new_map.insert(
                    "providerInstanceId".to_owned(),
                    Value::String(provider_thread.provider_instance_id.clone()),
                );
            }

            // description trimmed and dropped when empty
            if let Some(desc) = task_obj.get("description").and_then(|v| v.as_str()) {
                let trimmed = js_trim(desc);
                if trimmed.is_empty() {
                    new_map.remove("description");
                } else if trimmed != desc {
                    new_map.insert("description".to_owned(), Value::String(trimmed.to_owned()));
                }
            }

            let mut task_val = Value::Object(new_map);
            // normalize to wire order
            if let Some(norm) = normalize_background_task(&task_val) {
                task_val = norm;
            } else {
                continue;
            }
            by_task_id.insert_if_absent(task_id, task_val);
        }
    }

    // 5. turn items
    for pending in input.turn_items {
        let item = &pending.item;
        // keep those with item_type command_execution, dynamic_tool or subagent
        if !matches!(
            item.item_type.as_str(),
            "command_execution" | "dynamic_tool" | "subagent"
        ) {
            continue;
        }
        if !is_work_active(&item.status) {
            continue;
        }
        if item.item_type == "dynamic_tool"
            && let ShellTurnItemDetail::DynamicTool { input, .. } = &item.detail
            && is_persistent_dynamic_tool_input(input)
        {
            continue;
        }
        let task_id = native_task_id_from_turn_item(item);
        if task_id.is_empty() || by_task_id.contains(&task_id) {
            continue;
        }
        let mut task_val = pending_task_from_turn_item(&task_id, pending);
        if let Some(norm) = normalize_background_task(&task_val) {
            task_val = norm;
        } else {
            continue;
        }
        by_task_id.insert_if_absent(&task_id, task_val);
    }

    // 6. PR watch tasks inserted with set semantics (replace in place)
    for pr_task in pull_request_watch_tasks(input.pull_requests) {
        let task_id = pr_task
            .as_object()
            .and_then(|o| o.get("taskId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        if task_id.is_empty() {
            continue;
        }
        let mut task_val = pr_task;
        if let Some(norm) = normalize_background_task(&task_val) {
            task_val = norm;
        } else {
            continue;
        }
        by_task_id.set(&task_id, task_val);
    }

    // 8. Finally drop every subagent task whose childThreadId was already seen on an earlier kept subagent task.
    let mut seen_child: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut filtered = Vec::new();
    for task in by_task_id.order {
        let is_subagent = task
            .as_object()
            .and_then(|o| o.get("kind"))
            .and_then(|v| v.as_str())
            == Some("subagent");
        if is_subagent
            && let Some(child_id) = task
                .as_object()
                .and_then(|o| o.get("childThreadId"))
                .and_then(|v| v.as_str())
        {
            if seen_child.contains(child_id) {
                continue;
            }
            seen_child.insert(child_id.to_owned());
        }
        filtered.push(task);
    }

    filtered
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use crate::background_task_goal::normalize_background_task;
    use crate::provider_thread_payload::ShellProviderThread;
    use crate::shell_turn_item::decode_shell_turn_item;

    use super::{PendingTurnItem, PendingWorkInput, derive_pending_background_work};

    fn make_provider_thread(
        id: &str,
        provider_instance_id: &str,
        tasks: Vec<Value>,
    ) -> ShellProviderThread {
        ShellProviderThread {
            id: id.to_owned(),
            provider_instance_id: provider_instance_id.to_owned(),
            app_thread_id: None,
            owner_node_id: None,
            status: "idle".to_owned(),
            created_at: "2026-01-01T00:00:00.000Z".to_owned(),
            pending_background_tasks: tasks
                .into_iter()
                .filter_map(|t| normalize_background_task(&t))
                .collect(),
            goal: None,
        }
    }

    fn decode_pending(json_str: &str, owning: Option<&str>) -> PendingTurnItem {
        let item = decode_shell_turn_item(json_str).expect("decode item");
        PendingTurnItem {
            item,
            owning_provider_instance_id: owning.map(|s| s.to_owned()),
        }
    }

    fn c1() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"c1","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":{"driver":"codex","nativeId":"n1","strength":"strong"},"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"command_execution","input":"  npm test  "}"#,
            None,
        )
    }
    fn c2() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"c2","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"waiting","title":"  Tail log ","startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"command_execution","input":"  ","monitor":true}"#,
            None,
        )
    }
    fn c3() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"c3","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"completed","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"command_execution","input":"done"}"#,
            None,
        )
    }
    fn c5() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"c5","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"pending","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"command_execution","input":"  "}"#,
            None,
        )
    }
    fn c6() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"c6","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"idle","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"command_execution","input":"idle"}"#,
            None,
        )
    }
    fn d1() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"d1","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"pending","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"dynamic_tool","toolName":" html_render ","input":{}}"#,
            None,
        )
    }
    fn d2() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"d2","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"dynamic_tool","toolName":"x","input":{"persistent":true}}"#,
            None,
        )
    }
    fn d3() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"d3","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"dynamic_tool","toolName":null,"input":{"persistent":"yes"}}"#,
            None,
        )
    }
    fn s1() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"s1","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"subagent","subagentId":"sa1","origin":"provider_native","driver":"claudeAgent","providerInstanceId":"claudeAgent","childThreadId":"k","prompt":" Review ","result":null}"#,
            Some("claudeAgent"),
        )
    }
    fn s2() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"s2","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"subagent","subagentId":"sa2","origin":"provider_native","driver":"claudeAgent","providerInstanceId":"claudeAgent","childThreadId":"k","prompt":"dup","result":null}"#,
            None,
        )
    }
    fn s3() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"s3","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"subagent","subagentId":"sa3","origin":"app_owned","driver":"codex","providerInstanceId":"codex","childThreadId":null,"prompt":"","result":null}"#,
            None,
        )
    }
    fn f1() -> PendingTurnItem {
        decode_pending(
            r#"{"id":"f1","threadId":"t1","runId":"r1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z","type":"file_change","fileName":"a.ts"}"#,
            None,
        )
    }

    fn to_text(values: &[Value]) -> String {
        serde_json::to_string(values).unwrap()
    }

    fn run_test(input: PendingWorkInput, expected: &str) {
        let result = derive_pending_background_work(&input);
        let actual = to_text(&result);
        assert_eq!(actual, expected, "mismatch");
    }

    #[test]
    fn case1_active_run() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        let prs = vec![
            json!({"host":"GitHub.com","repository":"Org/Repo","number":1,"source":"created","snapshot":null,"watch":{"checksPending":false}}),
        ];
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: true,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[c1()],
                pull_requests: &prs,
            },
            "[]",
        );
    }

    #[test]
    fn case2_no_latest_run_prs() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        let c1_item = c1();
        let prs = vec![
            json!({"host":"GitHub.com","repository":"Org/Repo","number":1,"source":"created","snapshot":null,"watch":{"checksPending":false}}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":2,"source":"stack-dismissed","snapshot":null,"watch":{"checksPending":false}}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":3,"source":"created","snapshot":null}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":4,"source":"created","snapshot":null,"watch":{"checksPending":true}}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":5,"source":"created","snapshot":null,"watch":{"checksPending":false,"until":"merged"}}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":6,"source":"created","snapshot":{"state":"merged"},"watch":{"checksPending":false}}),
            json!({"host":"GitHub.com","repository":"Org/Repo","number":8,"source":"created","snapshot":null,"watch":{}}),
        ];
        run_test(
            PendingWorkInput {
                latest_run_status: None,
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[c1_item],
                pull_requests: &prs,
            },
            r#"[{"taskId":"pull-request-watch:github.com/org/repo#1","description":"Watching pull request #1","kind":"monitor"},{"taskId":"pull-request-watch:github.com/org/repo#4","description":"Watching pull request #4","awaited":true,"kind":"monitor"},{"taskId":"pull-request-watch:github.com/org/repo#5","description":"Watching pull request #5","awaited":true,"kind":"monitor"},{"taskId":"pull-request-watch:github.com/org/repo#6","description":"Watching pull request #6","awaited":true,"kind":"monitor"},{"taskId":"pull-request-watch:github.com/org/repo#8","description":"Watching pull request #8","awaited":true,"kind":"monitor"}]"#,
        );
    }

    #[test]
    fn case3_no_latest_no_prs() {
        run_test(
            PendingWorkInput {
                latest_run_status: None,
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[],
                turn_items: &[],
                pull_requests: &[],
            },
            "[]",
        );
    }

    #[test]
    fn case4_running_latest() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("running"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &[],
            },
            "[]",
        );
    }

    #[test]
    fn case5_queued_latest() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("queued"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &[],
            },
            "[]",
        );
    }

    #[test]
    fn case6_rolled_back_latest() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("rolled_back"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &[],
            },
            "[]",
        );
    }

    #[test]
    fn case7_waiting_latest() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("waiting"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &[],
            },
            r#"[{"taskId":"a","kind":"command"}]"#,
        );
    }

    #[test]
    fn case8_failed_latest() {
        let provider =
            make_provider_thread("p", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("failed"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &[],
            },
            r#"[{"taskId":"a","kind":"command"}]"#,
        );
    }

    #[test]
    fn case9_provider_tasks() {
        let p1 = make_provider_thread(
            "p1",
            "codex",
            vec![
                json!({"taskId":"a","description":"ls","kind":"command"}),
                json!({"taskId":"s","kind":"subagent","providerInstanceId":"opencode","childThreadId":"c1"}),
                json!({"itemId":"i9","taskId":"m","awaited":true,"kind":"monitor"}),
            ],
        );
        let p2 = make_provider_thread(
            "p2",
            "claudeAgent",
            vec![
                json!({"taskId":"a","kind":"background_task"}),
                json!({"taskId":"s2","kind":"subagent","childThreadId":"c1"}),
                json!({"taskId":"s3","kind":"subagent"}),
                json!({"taskId":"z","description":"Z","kind":"background_task"}),
            ],
        );
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[p1, p2],
                turn_items: &[],
                pull_requests: &[],
            },
            r#"[{"taskId":"a","description":"ls","kind":"command"},{"taskId":"s","kind":"subagent","providerInstanceId":"codex","childThreadId":"c1"},{"itemId":"i9","taskId":"m","awaited":true,"kind":"monitor"},{"taskId":"s3","kind":"subagent","providerInstanceId":"claudeAgent"},{"taskId":"z","description":"Z","kind":"background_task"}]"#,
        );
    }

    #[test]
    fn case10_active_provider_filter() {
        let p1 = make_provider_thread("p1", "codex", vec![json!({"taskId":"a","kind":"command"})]);
        let p2 = make_provider_thread("p2", "codex", vec![json!({"taskId":"b","kind":"command"})]);
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: false,
                active_provider_thread_id: Some("p2"),
                provider_threads: &[p1, p2],
                turn_items: &[],
                pull_requests: &[],
            },
            r#"[{"taskId":"b","kind":"command"}]"#,
        );
    }

    #[test]
    fn case11_turn_items() {
        let items = vec![
            c1(),
            c2(),
            c3(),
            c5(),
            c6(),
            d1(),
            d2(),
            d3(),
            s1(),
            s2(),
            s3(),
            f1(),
        ];
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[],
                turn_items: &items,
                pull_requests: &[],
            },
            r#"[{"taskId":"n1","description":"npm test","kind":"command"},{"taskId":"c2","description":"Tail log","kind":"monitor"},{"taskId":"c5","kind":"command"},{"taskId":"d1","description":"html_render","kind":"background_task"},{"taskId":"d3","kind":"background_task"},{"taskId":"s1","description":"Review","kind":"subagent","providerInstanceId":"claudeAgent","childThreadId":"k"},{"taskId":"s3","kind":"subagent"}]"#,
        );
    }

    #[test]
    fn case12_dedupe_provider_vs_item() {
        let provider = make_provider_thread(
            "p",
            "codex",
            vec![json!({"taskId":"n1","description":"from provider","kind":"command"})],
        );
        let prs = vec![
            json!({"host":"GitHub.com","repository":"Org/Repo","number":7,"source":"created","snapshot":null,"watch":{"checksPending":false}}),
        ];
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[c1()],
                pull_requests: &prs,
            },
            r#"[{"taskId":"n1","description":"from provider","kind":"command"},{"taskId":"pull-request-watch:github.com/org/repo#7","description":"Watching pull request #7","kind":"monitor"}]"#,
        );
    }

    #[test]
    fn case13_pr_overrides_same_id() {
        let provider = make_provider_thread(
            "p",
            "codex",
            vec![
                json!({"taskId":"pull-request-watch:github.com/org/repo#7","description":"old","kind":"command"}),
                json!({"taskId":"z","kind":"command"}),
            ],
        );
        let prs = vec![
            json!({"host":"GitHub.com","repository":"Org/Repo","number":7,"source":"created","snapshot":null,"watch":{"checksPending":false}}),
        ];
        run_test(
            PendingWorkInput {
                latest_run_status: Some("completed"),
                has_active_run: false,
                active_provider_thread_id: None,
                provider_threads: &[provider],
                turn_items: &[],
                pull_requests: &prs,
            },
            r#"[{"taskId":"pull-request-watch:github.com/org/repo#7","description":"Watching pull request #7","kind":"monitor"},{"taskId":"z","kind":"command"}]"#,
        );
    }

    #[test]
    fn pr_number_float_same_as_int() {
        // Regression: as_u64 drops 7.0, positive_int accepts both 7 and 7.0
        let pr_int = json!({"host":"GitHub.com","repository":"Org/Repo","number":7,"source":"created","snapshot":null,"watch":{"checksPending":false}});
        let pr_float = json!({"host":"GitHub.com","repository":"Org/Repo","number":7.0,"source":"created","snapshot":null,"watch":{"checksPending":false}});
        let input_int = PendingWorkInput {
            latest_run_status: None,
            has_active_run: false,
            active_provider_thread_id: None,
            provider_threads: &[],
            turn_items: &[],
            pull_requests: &[pr_int],
        };
        let input_float = PendingWorkInput {
            latest_run_status: None,
            has_active_run: false,
            active_provider_thread_id: None,
            provider_threads: &[],
            turn_items: &[],
            pull_requests: &[pr_float],
        };
        let result_int = derive_pending_background_work(&input_int);
        let result_float = derive_pending_background_work(&input_float);
        assert_eq!(result_int, result_float);
        assert_eq!(
            serde_json::to_string(&result_int).unwrap(),
            r#"[{"taskId":"pull-request-watch:github.com/org/repo#7","description":"Watching pull request #7","kind":"monitor"}]"#
        );
    }
}
