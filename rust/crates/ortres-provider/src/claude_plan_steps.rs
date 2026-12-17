//! Claude Code plan steps from `TodoWrite`, task tools, task files and `ExitPlanMode`,
//! ported from the pure helpers in
//! `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`.

use serde::Serialize;
use serde_json::Value;

pub const CLAUDE_TASK_TOOL_NAMES: [&str; 3] = ["TaskCreate", "TaskUpdate", "TaskList"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanStepStatus {
    Pending,
    Running,
    Completed,
}

/// `OrchestrationV2PlanStep` without the optional duration fields; serializes as
/// `{"id":..,"text":..,"status":..}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanStep {
    pub id: String,
    pub text: String,
    pub status: PlanStepStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeTask {
    pub text: String,
    pub status: PlanStepStatus,
}

/// `ClaudeTaskList`: insertion-ordered (a JS `Map`). Setting an existing id replaces it in
/// place, a new id goes to the end.
pub type ClaudeTaskList = Vec<(String, ClaudeTask)>;

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

fn claude_task_field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value.and_then(|value| field(value, key))
}

fn claude_task_string(value: Option<&Value>, key: &str) -> Option<String> {
    let raw = claude_task_field(value, key)?.as_str()?;
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn unwrap_record(input: &Value) -> Option<&Value> {
    if let Some(object) = input.as_object()
        && object.get("type").and_then(Value::as_str) == Some("record")
    {
        return object.get("value");
    }
    Some(input)
}

fn set_task(tasks: &mut ClaudeTaskList, id: String, task: ClaudeTask) {
    if let Some(entry) = tasks.iter_mut().find(|(key, _)| *key == id) {
        entry.1 = task;
    } else {
        tasks.push((id, task));
    }
}

fn is_js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(inner) => *inner,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub fn claude_todo_steps(input: &Value) -> Vec<PlanStep> {
    let Some(value) = unwrap_record(input) else {
        return Vec::new();
    };
    let Some(todos) = field(value, "todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut steps = Vec::new();
    for (index, todo) in todos.iter().enumerate() {
        let Some(object) = todo.as_object() else {
            continue;
        };
        let text = match object.get("content") {
            Some(Value::String(content)) => js_trim(content).to_string(),
            _ => String::new(),
        };
        if text.is_empty() {
            continue;
        }
        let status = match object.get("status") {
            Some(Value::String(status)) if status == "completed" => PlanStepStatus::Completed,
            Some(Value::String(status)) if status == "in_progress" => PlanStepStatus::Running,
            _ => PlanStepStatus::Pending,
        };
        steps.push(PlanStep {
            id: format!("todo-{index}"),
            text,
            status,
        });
    }
    steps
}

pub fn claude_task_status(value: Option<&Value>) -> Option<PlanStepStatus> {
    match value?.as_str()? {
        "pending" => Some(PlanStepStatus::Pending),
        "in_progress" => Some(PlanStepStatus::Running),
        "completed" => Some(PlanStepStatus::Completed),
        _ => None,
    }
}

pub fn claude_created_task_from_text(result: &Value) -> Option<(String, String)> {
    let Value::String(result) = result else {
        return None;
    };
    let rest = result.strip_prefix("Task #")?;
    let id_end = rest
        .char_indices()
        .find(|(_, character)| is_js_trim_char(*character))
        .map_or(rest.len(), |(index, _)| index);
    if id_end == 0 {
        return None;
    }
    let id = rest.get(..id_end)?;
    let after_id = rest.get(id_end..)?;
    let subject = after_id.strip_prefix(" created successfully: ")?;
    if subject.is_empty() {
        return None;
    }
    Some((id.to_string(), js_trim(subject).to_string()))
}

pub fn apply_claude_task_tool(
    tasks: &ClaudeTaskList,
    tool_name: &str,
    input: &Value,
    result: &Value,
) -> Option<ClaudeTaskList> {
    if tool_name == "TaskList" {
        let Value::Array(listed) = field(result, "tasks")? else {
            return None;
        };
        let mut next: ClaudeTaskList = Vec::new();
        for task in listed {
            let id = claude_task_string(Some(task), "id");
            let text = claude_task_string(Some(task), "subject");
            let status = claude_task_status(claude_task_field(Some(task), "status"));
            if let (Some(id), Some(text), Some(status)) = (id, text, status) {
                set_task(&mut next, id, ClaudeTask { text, status });
            }
        }
        return if next.is_empty() && tasks.is_empty() {
            None
        } else {
            Some(next)
        };
    }
    if tool_name == "TaskCreate" {
        let created = claude_task_field(Some(result), "task");
        let from_text = claude_created_task_from_text(result);
        let id = claude_task_string(created, "id")
            .or_else(|| from_text.as_ref().map(|(id, _)| id.clone()));
        let text = claude_task_string(created, "subject")
            .or_else(|| from_text.as_ref().map(|(_, subject)| subject.clone()))
            .or_else(|| claude_task_string(Some(input), "subject"));
        let (Some(id), Some(text)) = (id, text) else {
            return None;
        };
        let mut next = tasks.clone();
        set_task(
            &mut next,
            id,
            ClaudeTask {
                text,
                status: PlanStepStatus::Pending,
            },
        );
        return Some(next);
    }
    if tool_name != "TaskUpdate"
        || matches!(field(result, "success"), Some(Value::Bool(false)))
        || matches!(result, Value::String(text) if !text.starts_with("Updated task #"))
    {
        return None;
    }
    let id = claude_task_string(Some(input), "taskId")
        .or_else(|| claude_task_string(Some(result), "taskId"))?;
    let existing = tasks
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, task)| task.clone())?;
    let native_status = claude_task_field(Some(input), "status");
    if matches!(native_status, Some(Value::String(status)) if status == "deleted") {
        let mut next = tasks.clone();
        next.retain(|(key, _)| *key != id);
        return Some(next);
    }
    let text = claude_task_string(Some(input), "subject").unwrap_or_else(|| existing.text.clone());
    let status = claude_task_status(native_status).unwrap_or(existing.status);
    if text == existing.text && status == existing.status {
        return None;
    }
    let mut next = tasks.clone();
    set_task(&mut next, id, ClaudeTask { text, status });
    Some(next)
}

pub fn claude_task_steps(tasks: &ClaudeTaskList) -> Vec<PlanStep> {
    tasks
        .iter()
        .map(|(id, task)| PlanStep {
            id: format!("task-{id}"),
            text: task.text.clone(),
            status: task.status,
        })
        .collect()
}

pub fn claude_proposed_plan(input: &Value) -> Option<String> {
    let value = unwrap_record(input)?;
    let plan = field(value, "plan")?.as_str()?;
    let trimmed = js_trim(plan);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn claude_focus_requested_pane_plugin(message: &Value) -> Option<String> {
    if field(message, "type").and_then(Value::as_str) != Some("system")
        || field(message, "subtype").and_then(Value::as_str) != Some("ui_panes")
    {
        return None;
    }
    let pane_id = claude_task_string(Some(message), "focus_requested_id")?;
    let pane = claude_task_field(Some(message), "panes")
        .and_then(Value::as_array)
        .and_then(|panes| {
            panes.iter().find(|entry| {
                claude_task_field(Some(entry), "id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == pane_id)
            })
        });
    Some(claude_task_string(pane, "plugin").unwrap_or(pane_id))
}

pub fn claude_task_file_entry(contents: &str) -> Option<(String, ClaudeTask)> {
    let value: Value = serde_json::from_str(contents).ok()?;
    let object = value.as_object()?;
    let id = js_trim(object.get("id")?.as_str()?);
    let subject = js_trim(object.get("subject")?.as_str()?);
    if id.is_empty() || subject.is_empty() {
        return None;
    }
    let status = match object.get("status")?.as_str()? {
        "pending" => PlanStepStatus::Pending,
        "in_progress" => PlanStepStatus::Running,
        "completed" => PlanStepStatus::Completed,
        _ => return None,
    };
    if let Some(metadata) = object.get("metadata") {
        let Value::Object(metadata) = metadata else {
            return None;
        };
        if metadata.get("_internal").is_some_and(is_js_truthy) {
            return None;
        }
    }
    Some((
        id.to_string(),
        ClaudeTask {
            text: subject.to_string(),
            status,
        },
    ))
}

pub fn claude_task_list_dir_name(list_id: &str) -> String {
    let mut name = String::with_capacity(list_id.len());
    for unit in list_id.encode_utf16() {
        match char::from_u32(u32::from(unit)) {
            Some(character)
                if character.is_ascii_alphanumeric() || character == '_' || character == '-' =>
            {
                name.push(character);
            }
            _ => name.push('-'),
        }
    }
    name
}

fn claude_task_file_number(name: &str) -> Option<f64> {
    let digits = name.strip_suffix(".json")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match digits.parse::<f64>() {
        Ok(number) => Some(number),
        Err(_) => Some(f64::INFINITY),
    }
}

pub fn sorted_claude_task_file_names(names: &[String]) -> Vec<String> {
    let mut files: Vec<(String, f64)> = names
        .iter()
        .filter_map(|name| claude_task_file_number(name).map(|number| (name.clone(), number)))
        .collect();
    files.sort_by(|left, right| left.1.total_cmp(&right.1));
    files.into_iter().map(|(name, _)| name).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(text: &str, status: PlanStepStatus) -> ClaudeTask {
        ClaudeTask {
            text: text.to_string(),
            status,
        }
    }

    fn pair(id: &str, text: &str, status: PlanStepStatus) -> (String, ClaudeTask) {
        (id.to_string(), task(text, status))
    }

    #[test]
    fn maps_todos_to_plan_steps() {
        let input = json!({
            "todos": [
                {"content": " Write tests ", "status": "in_progress"},
                {"content": "", "status": "completed"},
                "x",
                {"content": "Ship", "status": "completed"},
                {"content": "Plan", "status": "weird"},
                {"content": 5}
            ]
        });
        assert_eq!(
            serde_json::to_string(&claude_todo_steps(&input)).unwrap(),
            "[{\"id\":\"todo-0\",\"text\":\"Write tests\",\"status\":\"running\"},{\"id\":\"todo-3\",\"text\":\"Ship\",\"status\":\"completed\"},{\"id\":\"todo-4\",\"text\":\"Plan\",\"status\":\"pending\"}]"
        );
        let record =
            json!({"type": "record", "value": {"todos": [{"content": "A", "status": "pending"}]}});
        assert_eq!(
            serde_json::to_string(&claude_todo_steps(&record)).unwrap(),
            "[{\"id\":\"todo-0\",\"text\":\"A\",\"status\":\"pending\"}]"
        );
        let missing_value = json!({"type": "record", "todos": [{"content": "B"}]});
        assert!(claude_todo_steps(&missing_value).is_empty());
        assert!(claude_todo_steps(&json!({"todos": "no"})).is_empty());
        assert!(claude_todo_steps(&json!(null)).is_empty());
    }

    #[test]
    fn applies_task_tools_in_order() {
        let empty: ClaudeTaskList = Vec::new();
        let t = apply_claude_task_tool(
            &empty,
            "TaskCreate",
            &json!({"subject": "Input subject"}),
            &json!({"task": {"id": "1", "subject": " Write parser "}}),
        )
        .unwrap();
        assert_eq!(t, vec![pair("1", "Write parser", PlanStepStatus::Pending)]);

        let t = apply_claude_task_tool(
            &t,
            "TaskCreate",
            &json!({"subject": "From input"}),
            &json!("Task #2 created successfully:   Add tests  \nmore"),
        )
        .unwrap();
        assert_eq!(
            t,
            vec![
                pair("1", "Write parser", PlanStepStatus::Pending),
                pair("2", "Add tests  \nmore", PlanStepStatus::Pending),
            ]
        );

        let with_three = apply_claude_task_tool(
            &t,
            "TaskCreate",
            &json!({"subject": "S"}),
            &json!({"task": {"id": "3"}}),
        )
        .unwrap();
        let mut expected = t.clone();
        expected.push(pair("3", "S", PlanStepStatus::Pending));
        assert_eq!(with_three, expected);

        assert_eq!(
            apply_claude_task_tool(&t, "TaskCreate", &json!({}), &json!({"task": {"id": "  "}})),
            None
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskCreate",
                &json!({"subject": "Only input"}),
                &json!("Task #9 created successfully: ")
            ),
            None
        );

        let updated = apply_claude_task_tool(
            &t,
            "TaskUpdate",
            &json!({"taskId": "1", "status": "in_progress"}),
            &json!({"success": true}),
        )
        .unwrap();
        assert_eq!(
            updated,
            vec![
                pair("1", "Write parser", PlanStepStatus::Running),
                pair("2", "Add tests  \nmore", PlanStepStatus::Pending),
            ]
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskUpdate",
                &json!({"taskId": "1", "status": "in_progress"}),
                &json!({"success": false})
            ),
            None
        );
        let completed = apply_claude_task_tool(
            &t,
            "TaskUpdate",
            &json!({"taskId": "1", "status": "completed"}),
            &json!("Updated task #1 status"),
        )
        .unwrap();
        assert_eq!(
            completed[0],
            pair("1", "Write parser", PlanStepStatus::Completed)
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskUpdate",
                &json!({"taskId": "1", "status": "completed"}),
                &json!("Failed")
            ),
            None
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskUpdate",
                &json!({"taskId": "1", "status": "pending"}),
                &json!({})
            ),
            None
        );
        let renamed = apply_claude_task_tool(
            &t,
            "TaskUpdate",
            &json!({"taskId": "1", "subject": "Renamed"}),
            &json!({}),
        )
        .unwrap();
        assert_eq!(
            renamed,
            vec![
                pair("1", "Renamed", PlanStepStatus::Pending),
                pair("2", "Add tests  \nmore", PlanStepStatus::Pending),
            ]
        );
        let deleted = apply_claude_task_tool(
            &t,
            "TaskUpdate",
            &json!({"taskId": "2", "status": "deleted"}),
            &json!({}),
        )
        .unwrap();
        assert_eq!(
            deleted,
            vec![pair("1", "Write parser", PlanStepStatus::Pending)]
        );
        let from_result_id = apply_claude_task_tool(
            &t,
            "TaskUpdate",
            &json!({"status": "completed"}),
            &json!({"taskId": "2"}),
        )
        .unwrap();
        assert_eq!(
            from_result_id[1],
            pair("2", "Add tests  \nmore", PlanStepStatus::Completed)
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskUpdate",
                &json!({"taskId": "7", "status": "completed"}),
                &json!({})
            ),
            None
        );
        assert_eq!(
            apply_claude_task_tool(
                &t,
                "TaskUpdate",
                &json!({"taskId": "1", "status": "bogus"}),
                &json!({})
            ),
            None
        );

        let listed = json!({"tasks": [
            {"id": "5", "subject": "Five", "status": "completed"},
            {"id": "6", "subject": "Six", "status": "deleted"},
            {"id": "7", "subject": " ", "status": "pending"},
            {"id": " 8 ", "subject": "Eight", "status": "in_progress"}
        ]});
        let listed_tasks = apply_claude_task_tool(&t, "TaskList", &json!({}), &listed).unwrap();
        assert_eq!(
            listed_tasks,
            vec![
                pair("5", "Five", PlanStepStatus::Completed),
                pair("8", "Eight", PlanStepStatus::Running),
            ]
        );
        assert_eq!(
            apply_claude_task_tool(&empty, "TaskList", &json!({}), &json!({"tasks": []})),
            None
        );
        assert_eq!(
            apply_claude_task_tool(&t, "TaskList", &json!({}), &json!({"tasks": []})),
            Some(Vec::new())
        );
        assert_eq!(
            apply_claude_task_tool(&t, "TaskList", &json!({}), &json!({})),
            None
        );
        assert_eq!(
            apply_claude_task_tool(&t, "Other", &json!({}), &json!({})),
            None
        );

        assert_eq!(
            serde_json::to_string(&claude_task_steps(&t)).unwrap(),
            "[{\"id\":\"task-1\",\"text\":\"Write parser\",\"status\":\"pending\"},{\"id\":\"task-2\",\"text\":\"Add tests  \\nmore\",\"status\":\"pending\"}]"
        );
    }

    #[test]
    fn extracts_proposed_plan() {
        assert_eq!(
            claude_proposed_plan(&json!({"plan": "  # Plan\n1. x  "})),
            Some("# Plan\n1. x".to_string())
        );
        assert_eq!(
            claude_proposed_plan(&json!({"type": "record", "value": {"plan": "P"}})),
            Some("P".to_string())
        );
        assert_eq!(claude_proposed_plan(&json!({"plan": "   "})), None);
        assert_eq!(claude_proposed_plan(&json!("plan")), None);
    }

    #[test]
    fn finds_focus_requested_pane_plugin() {
        let base = |extra: Value| {
            let mut object = json!({"type": "system", "subtype": "ui_panes"});
            if let (Some(target), Some(extra)) = (object.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            object
        };
        assert_eq!(
            claude_focus_requested_pane_plugin(&base(json!({
                "focus_requested_id": "p1",
                "panes": [{"id": "p0", "plugin": "x"}, {"id": "p1", "plugin": " vim-mod "}]
            }))),
            Some("vim-mod".to_string())
        );
        assert_eq!(
            claude_focus_requested_pane_plugin(&base(json!({
                "focus_requested_id": " p1 ",
                "panes": [{"id": "p1", "plugin": "x"}]
            }))),
            Some("x".to_string())
        );
        assert_eq!(
            claude_focus_requested_pane_plugin(&base(json!({
                "focus_requested_id": "p2",
                "panes": [{"id": "p2"}]
            }))),
            Some("p2".to_string())
        );
        assert_eq!(
            claude_focus_requested_pane_plugin(&base(json!({"panes": []}))),
            None
        );
        assert_eq!(
            claude_focus_requested_pane_plugin(&json!({
                "type": "user",
                "subtype": "ui_panes",
                "focus_requested_id": "p"
            })),
            None
        );
    }

    #[test]
    fn decodes_task_files() {
        assert_eq!(
            claude_task_file_entry(
                r#"{"id":"1","subject":"Write parser","status":"pending","blocks":[]}"#
            ),
            Some(pair("1", "Write parser", PlanStepStatus::Pending))
        );
        assert_eq!(
            claude_task_file_entry(r#"{"id":" 2 ","subject":"  Spaced  ","status":"in_progress"}"#),
            Some(pair("2", "Spaced", PlanStepStatus::Running))
        );
        let rejected = [
            r#"{"id":"3","subject":"X","status":"deleted"}"#,
            r#"{"id":"","subject":"X","status":"pending"}"#,
            r#"{"id":"5","subject":"X","status":"completed","metadata":[]}"#,
            r#"{"id":5,"subject":"X","status":"pending"}"#,
            "not json",
            "",
            r#"{"id":"6","subject":"   ","status":"pending"}"#,
            r#"{"id":"4","subject":"X","status":"completed","metadata":{"_internal":true}}"#,
        ];
        for contents in rejected {
            assert_eq!(
                claude_task_file_entry(contents),
                None,
                "contents: {contents}"
            );
        }
    }

    #[test]
    fn builds_task_directory_names() {
        assert_eq!(claude_task_list_dir_name("abc_DEF-123"), "abc_DEF-123");
        assert_eq!(claude_task_list_dir_name("sess:1/2 x"), "sess-1-2-x");
        assert_eq!(claude_task_list_dir_name("é😀"), "---");
        assert_eq!(claude_task_list_dir_name(""), "");
    }

    #[test]
    fn sorts_task_file_names_numerically() {
        let names: Vec<String> = [
            "10.json",
            "2.json",
            "1.json",
            "x.json",
            "3.JSON",
            "002.json",
            "4.json.bak",
            ".json",
            "7.json",
        ]
        .iter()
        .map(|name| (*name).to_string())
        .collect();
        assert_eq!(
            sorted_claude_task_file_names(&names),
            vec![
                "1.json".to_string(),
                "2.json".to_string(),
                "002.json".to_string(),
                "7.json".to_string(),
                "10.json".to_string(),
            ]
        );
    }
}
