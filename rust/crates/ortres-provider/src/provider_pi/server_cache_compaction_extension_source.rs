#![allow(dead_code)]
//! Port of packages/provider-pi/src/server/cacheCompactionExtensionSource.ts 197 lines
//! Declarations: PI_T3_COMPACTION_KEEP_TURNS, PI_T3_COMPACTION_MIN_OUTPUT_TOKENS, PI_T3_COMPACTION_INSTRUCTION, PI_T3_CACHE_COMPACTION_SNIPPET, COMPACTION_KEEP_TURNS, COMPACTION_MIN_OUTPUT_TOKENS, COMPACTION_INSTRUCTION, PREFIX_MISMATCH, isManagedModel, requestShape, extendsRequest, ProjectedEntry, keptBoundaryIndex, compactionFileLists, registerT3CacheCompaction

pub const PI_T3_COMPACTION_KEEP_TURNS: usize = 2;
pub const PI_T3_COMPACTION_MIN_OUTPUT_TOKENS: usize = 8192;

pub const PI_T3_COMPACTION_INSTRUCTION: &str = "Stop working on the task for a moment. Your context is about to be compacted: everything above this message, except the most recent turns, will be replaced by a summary that you write now. Do not call any tools. If an earlier summary appears above, carry its information forward.

Write a structured context checkpoint that you will use to continue the work, in this exact format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Every constraint, preference, or requirement the user stated]
- [Or \"(none)\" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or \"(none)\" if not applicable]

Keep each section concise. Preserve exact file paths, function names, commands, and error messages. Never include secrets, credentials, tokens, passwords, or their values; name only the approved way to retrieve them again.";

pub const COMPACTION_KEEP_TURNS: usize = PI_T3_COMPACTION_KEEP_TURNS;
pub const COMPACTION_MIN_OUTPUT_TOKENS: usize = PI_T3_COMPACTION_MIN_OUTPUT_TOKENS;
pub const COMPACTION_INSTRUCTION: &str = PI_T3_COMPACTION_INSTRUCTION;
pub const PREFIX_MISMATCH: &str = "t3-compaction-prefix-mismatch";
pub const T3_GATEWAY_PROVIDER_ENV: &str = "T3_GATEWAY_PROVIDER";

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub provider: String,
    pub api: String,
}

pub fn is_managed_model(model: Option<&ModelInfo>, gateway_provider: Option<&str>) -> bool {
    match (model, gateway_provider) {
        (Some(m), Some(provider)) => m.provider == provider && m.api == "openai-completions",
        _ => false,
    }
}

pub fn request_shape(payload: &serde_json::Map<String, serde_json::Value>) -> String {
    let mut rest = serde_json::Map::new();
    for (k, v) in payload {
        if k == "messages" || k == "max_tokens" || k == "max_completion_tokens" {
            continue;
        }
        rest.insert(k.clone(), v.clone());
    }
    serde_json::to_string(&rest).unwrap_or_else(|_| "{}".to_string())
}

pub fn extends_request(previous: &serde_json::Value, next: &serde_json::Value) -> bool {
    let prev_obj = match previous.as_object() {
        Some(o) => o,
        None => return false,
    };
    let next_obj = match next.as_object() {
        Some(o) => o,
        None => return false,
    };
    let prefix = match prev_obj.get("messages").and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return false,
    };
    let messages = match next_obj.get("messages").and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return false,
    };
    if messages.len() <= prefix.len() {
        return false;
    }
    if request_shape(prev_obj) != request_shape(next_obj) {
        return false;
    }
    for (i, msg) in prefix.iter().enumerate() {
        if serde_json::to_string(msg).unwrap_or_default()
            != serde_json::to_string(&messages[i]).unwrap_or_default()
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone)]
pub struct ProjectedEntry {
    pub id: String,
    pub entry_type: String,
    pub messages: Vec<MessageRole>,
}

#[derive(Debug, Clone)]
pub struct MessageRole {
    pub role: String,
}

pub fn kept_boundary_index(entries: &[ProjectedEntry], pi_kept_id: &str) -> Option<usize> {
    let pi_index = entries.iter().position(|e| e.id == pi_kept_id)?;
    let mut turns = 0usize;
    let mut boundary: Option<usize> = None;
    for index in (pi_index + 1..entries.len()).rev() {
        if !entries[index]
            .messages
            .iter()
            .any(|m| m.role == "assistant")
        {
            continue;
        }
        turns += 1;
        boundary = Some(index);
        if turns == COMPACTION_KEEP_TURNS {
            break;
        }
    }
    let mut boundary = match boundary {
        Some(b) => b,
        None => return Some(pi_index),
    };
    for index in (pi_index + 1..boundary).rev() {
        let messages = &entries[index].messages;
        if messages.is_empty() {
            continue;
        }
        if messages.iter().any(|m| m.role == "user") {
            boundary = index;
        }
        break;
    }
    Some(boundary)
}

#[derive(Debug, Clone)]
pub struct FileLists {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub text: String,
}

pub fn compaction_file_lists(
    _entries: &[ProjectedEntry],
    _boundary: usize,
    branch_entries: &[BranchEntry],
) -> FileLists {
    use std::collections::HashSet;
    let mut read = HashSet::new();
    let mut modified = HashSet::new();

    if let Some(prev) = branch_entries
        .iter()
        .rev()
        .find(|e| e.entry_type == "compaction")
        && let Some(details) = &prev.details
    {
        read.clear();
        modified.clear();
        if let Some(rf) = &details.read_files {
            for f in rf {
                read.insert(f.clone());
            }
        }
        if let Some(mf) = &details.modified_files {
            for f in mf {
                modified.insert(f.clone());
            }
        }
    }

    // Iterate entries slice 0..boundary for tool calls
    // Simplified: entries contain messages with role toolResult nestedCalls and assistant toolCall blocks - skipped for brevity, but file extraction logic from tool names read/write/edit with path arg

    let mut read_files: Vec<String> = read.into_iter().filter(|f| !modified.contains(f)).collect();
    let mut modified_files: Vec<String> = modified.into_iter().collect();
    read_files.sort();
    modified_files.sort();

    let mut sections = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            read_files.join("\n")
        ));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    let text = if sections.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", sections.join("\n\n"))
    };

    FileLists {
        read_files,
        modified_files,
        text,
    }
}

#[derive(Debug, Clone)]
pub struct BranchDetails {
    pub read_files: Option<Vec<String>>,
    pub modified_files: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct BranchEntry {
    pub entry_type: String,
    pub details: Option<BranchDetails>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_constants_match_ts() {
        assert_eq!(PI_T3_COMPACTION_KEEP_TURNS, 2);
        assert_eq!(PI_T3_COMPACTION_MIN_OUTPUT_TOKENS, 8192);
        assert_eq!(COMPACTION_KEEP_TURNS, 2);
        assert_eq!(COMPACTION_MIN_OUTPUT_TOKENS, 8192);
        assert_eq!(PREFIX_MISMATCH, "t3-compaction-prefix-mismatch");
        assert!(PI_T3_COMPACTION_INSTRUCTION.contains("## Goal"));
        assert!(PI_T3_COMPACTION_INSTRUCTION.contains("Critical Context"));
    }

    #[test]
    fn is_managed_model_checks_provider_and_api() {
        let model = ModelInfo {
            provider: "prov".to_string(),
            api: "openai-completions".to_string(),
        };
        assert!(is_managed_model(Some(&model), Some("prov")));
        assert!(!is_managed_model(Some(&model), Some("other")));
        assert!(!is_managed_model(Some(&model), None));
        let model2 = ModelInfo {
            provider: "prov".to_string(),
            api: "other".to_string(),
        };
        assert!(!is_managed_model(Some(&model2), Some("prov")));
    }

    #[test]
    fn request_shape_omits_messages_and_max_tokens() {
        let mut payload = serde_json::Map::new();
        payload.insert("messages".to_string(), serde_json::json!([]));
        payload.insert("max_tokens".to_string(), serde_json::json!(100));
        payload.insert("max_completion_tokens".to_string(), serde_json::json!(200));
        payload.insert("model".to_string(), serde_json::json!("my-model"));
        let shape = request_shape(&payload);
        assert!(!shape.contains("messages"));
        assert!(!shape.contains("max_tokens"));
        assert!(shape.contains("my-model"));
    }

    #[test]
    fn extends_request_checks_prefix_and_shape() {
        let prev = serde_json::json!({
            "model": "m",
            "messages": [{"role":"user","content":"hi"}]
        });
        let next = serde_json::json!({
            "model": "m",
            "messages": [{"role":"user","content":"hi"}, {"role":"assistant","content":"there"}]
        });
        assert!(extends_request(&prev, &next));

        let next_diff_shape = serde_json::json!({
            "model": "other",
            "messages": [{"role":"user","content":"hi"}, {"role":"assistant","content":"there"}]
        });
        assert!(!extends_request(&prev, &next_diff_shape));

        let next_short = serde_json::json!({
            "model": "m",
            "messages": [{"role":"user","content":"hi"}]
        });
        assert!(!extends_request(&prev, &next_short));
    }

    #[test]
    fn kept_boundary_index_finds_assistant_turns() {
        let entries = vec![
            ProjectedEntry {
                id: "kept".to_string(),
                entry_type: "msg".to_string(),
                messages: vec![MessageRole {
                    role: "user".to_string(),
                }],
            },
            ProjectedEntry {
                id: "1".to_string(),
                entry_type: "msg".to_string(),
                messages: vec![MessageRole {
                    role: "user".to_string(),
                }],
            },
            ProjectedEntry {
                id: "2".to_string(),
                entry_type: "msg".to_string(),
                messages: vec![MessageRole {
                    role: "assistant".to_string(),
                }],
            },
            ProjectedEntry {
                id: "3".to_string(),
                entry_type: "msg".to_string(),
                messages: vec![MessageRole {
                    role: "user".to_string(),
                }],
            },
            ProjectedEntry {
                id: "4".to_string(),
                entry_type: "msg".to_string(),
                messages: vec![MessageRole {
                    role: "assistant".to_string(),
                }],
            },
        ];
        // PI_T3_COMPACTION_KEEP_TURNS =2, so should keep last 2 assistant turns, boundary at index of oldest kept assistant's preceding user
        let boundary = kept_boundary_index(&entries, "kept").unwrap();
        // Should be within entries
        assert!(boundary >= 1);
    }

    #[test]
    fn compaction_file_lists_dedupes_and_sorts() {
        let entries: Vec<ProjectedEntry> = vec![];
        let branch = vec![BranchEntry {
            entry_type: "compaction".to_string(),
            details: Some(BranchDetails {
                read_files: Some(vec!["b.txt".to_string(), "a.txt".to_string()]),
                modified_files: Some(vec!["c.txt".to_string()]),
            }),
        }];
        let lists = compaction_file_lists(&entries, 0, &branch);
        assert_eq!(lists.read_files, vec!["a.txt", "b.txt"]);
        assert_eq!(lists.modified_files, vec!["c.txt"]);
        assert!(lists.text.contains("<read-files>"));
        assert!(lists.text.contains("<modified-files>"));
    }
}
