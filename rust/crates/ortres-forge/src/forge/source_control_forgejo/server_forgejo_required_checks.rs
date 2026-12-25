#![allow(dead_code)]

//! Port of `packages/source-control-forgejo/src/server/forgejoRequiredChecks.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `ForgejoBranchStatusChecks`: the governing protection rule reported by the branch endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoBranchStatusChecks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_status_check: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_check_contexts: Option<Vec<String>>,
}

/// `UNSUPPORTED_GLOB`: characters the glob matcher does not handle (`[`, `]`, `{`, `}`, `\`).
pub const UNSUPPORTED_GLOB: &[char] = &['[', ']', '{', '}', '\\'];

fn has_unsupported_glob(context: &str) -> bool {
    context
        .chars()
        .any(|character| UNSUPPORTED_GLOB.contains(&character))
}

/// `matchesContext`: linear two-pointer glob match where `*` and `**` match any run of characters
/// (including `/`) and `?` matches one character.
pub fn matches_context(glob: &str, name: &str) -> bool {
    let pattern: Vec<char> = glob.chars().collect();
    let text: Vec<char> = name.chars().collect();
    let mut p = 0usize;
    let mut t = 0usize;
    let mut star: Option<usize> = None;
    let mut resume = 0usize;
    while t < text.len() {
        // Wildcard first, so a literal `*` in the name never consumes the pattern's `*`.
        if pattern.get(p) == Some(&'*') {
            star = Some(p);
            p += 1;
            resume = t;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while pattern.get(p) == Some(&'*') {
        p += 1;
    }
    p == pattern.len()
}

fn unique_contexts(contexts: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for context in contexts {
        if seen.insert(context.clone()) {
            unique.push(context.clone());
        }
    }
    unique
}

fn check_name(check: &Value) -> &str {
    check.get("name").and_then(Value::as_str).unwrap_or("")
}

/// `markRequiredForgejoChecks`: marks checks matching enabled required patterns as `required`,
/// appends pending entries for missing patterns, and refuses patterns it cannot evaluate with a
/// pending entry instead of passing them.
pub fn mark_required_forgejo_checks(
    checks: &[Value],
    branch: &ForgejoBranchStatusChecks,
) -> Vec<Value> {
    let contexts: Vec<String> = if branch.enable_status_check == Some(true) {
        branch.status_check_contexts.clone().unwrap_or_default()
    } else {
        Vec::new()
    };
    if contexts.is_empty() {
        return checks.to_vec();
    }
    let unsupported = unique_contexts(
        &contexts
            .iter()
            .filter(|context| has_unsupported_glob(context))
            .cloned()
            .collect::<Vec<_>>(),
    );
    if !unsupported.is_empty() {
        // Keep all observed checks gating, but never pass a policy we cannot evaluate.
        let mut result = checks.to_vec();
        result.extend(unsupported.into_iter().map(|name| {
            json!({
                "name": name,
                "status": "pending",
                "description": "Required check pattern cannot be evaluated.",
                "url": null,
            })
        }));
        return result;
    }
    let patterns = unique_contexts(&contexts);
    let marked: Vec<Value> = checks
        .iter()
        .map(|check| {
            if patterns
                .iter()
                .any(|pattern| matches_context(pattern, check_name(check)))
            {
                let mut object: Map<String, Value> = check.as_object().cloned().unwrap_or_default();
                object.insert("required".to_string(), Value::Bool(true));
                Value::Object(object)
            } else {
                check.clone()
            }
        })
        .collect();
    // Forgejo keeps an unmatched required pattern pending, including wildcards.
    let mut missing = Vec::new();
    for name in patterns {
        if !name.trim().is_empty()
            && !checks
                .iter()
                .any(|check| matches_context(&name, check_name(check)))
        {
            missing.push(json!({
                "name": name,
                "status": "pending",
                "description": null,
                "url": null,
                "required": true,
            }));
        }
    }
    let mut result = marked;
    result.extend(missing);
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn branch(enabled: bool, contexts: Option<&[&str]>) -> ForgejoBranchStatusChecks {
        ForgejoBranchStatusChecks {
            enable_status_check: Some(enabled),
            status_check_contexts: contexts.map(|contexts| {
                contexts
                    .iter()
                    .map(|context| (*context).to_string())
                    .collect()
            }),
        }
    }

    fn check(name: &str) -> Value {
        json!({"name": name, "status": "completed", "description": "ok", "url": "https://example.com"})
    }

    #[test]
    fn disabled_or_empty_contexts_leave_checks_untouched() {
        let checks = vec![check("build")];
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(false, Some(&["build"]))),
            checks
        );
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(true, None)),
            checks
        );
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(true, Some(&[]))),
            checks
        );
        let default = ForgejoBranchStatusChecks::default();
        assert_eq!(mark_required_forgejo_checks(&checks, &default), checks);
    }

    #[test]
    fn glob_matching_handles_star_question_and_slash() {
        assert!(matches_context("build", "build"));
        assert!(!matches_context("build", "builds"));
        assert!(matches_context("build?", "build1"));
        assert!(!matches_context("build?", "build"));
        assert!(matches_context("build*", "build-and-test"));
        assert!(matches_context("*test*", "unit-test-job"));
        assert!(matches_context("**test**", "unit/test/job"));
        assert!(matches_context("a*b*c", "a-x-b-y-c"));
        assert!(matches_context("*", ""));
        assert!(matches_context("**", "anything/at/all"));
        assert!(!matches_context("a*b", "a-b-c"));
        assert!(matches_context("build/*", "build/lint"));
        assert!(matches_context("*", "literal*name"));
        assert!(!matches_context("", "x"));
        assert!(matches_context("", ""));
    }

    #[test]
    fn marks_matching_checks_and_appends_unmatched_patterns() {
        let checks = vec![check("build"), check("unit-test"), check("other")];
        let result = mark_required_forgejo_checks(
            &checks,
            &branch(true, Some(&["build", "unit-*", "lint", "build"])),
        );
        assert_eq!(result.len(), 4);
        assert_eq!(result[0]["required"], true);
        assert_eq!(result[1]["required"], true);
        assert!(result[2].get("required").is_none());
        assert_eq!(
            result[3],
            json!({"name": "lint", "status": "pending", "description": null, "url": null, "required": true})
        );
    }

    #[test]
    fn skips_blank_missing_contexts() {
        let checks = vec![check("build")];
        let result = mark_required_forgejo_checks(&checks, &branch(true, Some(&["build", "  "])));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["name"], "build");
        assert_eq!(result[0]["required"], true);
    }

    #[test]
    fn unsupported_glob_patterns_are_reported_pending_and_not_applied() {
        let checks = vec![check("build")];
        let result = mark_required_forgejo_checks(
            &checks,
            &branch(
                true,
                Some(&["build", "release/[ab]", "release/[ab]", "x{1,2}", "a\\b"]),
            ),
        );
        assert_eq!(result.len(), 4);
        assert_eq!(result[0], checks[0]);
        assert_eq!(
            result[1],
            json!({
                "name": "release/[ab]",
                "status": "pending",
                "description": "Required check pattern cannot be evaluated.",
                "url": null,
            })
        );
        assert_eq!(result[2]["name"], "x{1,2}");
        assert_eq!(result[3]["name"], "a\\b");
    }

    #[test]
    fn deserializes_branch_fields_and_optional_globs() {
        let parsed: ForgejoBranchStatusChecks = serde_json::from_value(
            json!({"enable_status_check": true, "status_check_contexts": ["build", "test*"]}),
        )
        .unwrap();
        assert_eq!(parsed.enable_status_check, Some(true));
        assert_eq!(
            parsed.status_check_contexts,
            Some(vec!["build".to_string(), "test*".to_string()])
        );
        let empty: ForgejoBranchStatusChecks = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.enable_status_check, None);
        assert_eq!(empty.status_check_contexts, None);
        assert_eq!(UNSUPPORTED_GLOB, &['[', ']', '{', '}', '\\']);
    }
}
