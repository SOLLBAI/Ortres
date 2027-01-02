use ortres_shared::js_json;
use serde_json::{Map, Value};

use crate::model_selection::normalize_model_selection;
use crate::payload_scalars::{agent_profile_id, git_ref_name, iso_time, trimmed_non_empty};
use crate::pull_request_links::{normalize_linked_pull_request, normalize_pull_request_link};
use crate::thread_issues_guest_share::{normalize_guest_share, normalize_issues};
use crate::thread_origin_fields::{
    CREATED_BY, CREATION_SOURCE, HISTORY_ORIGIN, INTERACTION_MODE, RUNTIME_MODE, literal,
    normalize_delegated_from, normalize_forked_from, normalize_lineage, normalize_link_origin,
    normalize_workflow_run,
};
use crate::thread_small_fields::{
    lenient_opens, normalize_last_title_regeneration, normalize_limit_recovery,
    normalize_rollback_failure, normalize_rollback_unrestored, normalize_title_regeneration,
    stored_group, stored_tags,
};

fn nullable_with(value: &Value, f: fn(&Value) -> Option<String>) -> Option<Value> {
    if value.is_null() {
        Some(Value::Null)
    } else {
        f(value).map(Value::String)
    }
}

fn nullable_normalized(value: &Value, f: fn(&Value) -> Option<Value>) -> Option<Value> {
    if value.is_null() {
        Some(Value::Null)
    } else {
        f(value)
    }
}

fn optional_string_nullable(
    obj: &Map<String, Value>,
    key: &str,
    f: fn(&Value) -> Option<String>,
) -> Option<Option<Value>> {
    match obj.get(key) {
        None => Some(None),
        Some(v) => {
            let normalized = nullable_with(v, f)?;
            Some(Some(normalized))
        }
    }
}

fn optional_normalized_nullable(
    obj: &Map<String, Value>,
    key: &str,
    f: fn(&Value) -> Option<Value>,
) -> Option<Option<Value>> {
    match obj.get(key) {
        None => Some(None),
        Some(v) => {
            let normalized = nullable_normalized(v, f)?;
            Some(Some(normalized))
        }
    }
}

fn optional_iso_nullable(obj: &Map<String, Value>, key: &str) -> Option<Option<Value>> {
    match obj.get(key) {
        None => Some(None),
        Some(v) => {
            if v.is_null() {
                Some(Some(Value::Null))
            } else {
                Some(Some(Value::String(iso_time(v)?)))
            }
        }
    }
}

/// `decodeThreadPayload` then encode. `None` when the text is not JSON or Node would reject it.
pub fn decode_thread_payload(payload_json: &str) -> Option<Value> {
    app_thread(&serde_json::from_str(payload_json).ok()?)
}

/// `PullRequestThread` of `ProjectionStore.ts` (the thread's fields a pull request read needs)
/// decoded then encoded, keys in this order.
pub fn decode_pull_request_thread(payload_json: &str) -> Option<Value> {
    const FIELDS: [&str; 13] = [
        "id",
        "projectId",
        "lineage",
        "createdAt",
        "updatedAt",
        "branch",
        "worktreePath",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "linkedPullRequest",
        "branchPullRequest",
        "pullRequests",
    ];
    let stored = js_json::parse(payload_json)?;
    let stored = stored.as_object()?;
    // The other required fields of a thread, so that only these fields can fail the decode.
    let mut thread = serde_json::json!({
        "createdBy": "user",
        "creationSource": "web",
        "title": "title",
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "model" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "activeProviderThreadId": null,
        "forkedFrom": null,
        "deletedAt": null,
    });
    for key in FIELDS {
        if let Some(value) = stored.get(key) {
            thread[key] = value.clone();
        }
    }
    let mut decoded = app_thread(&thread)?;
    let fields = FIELDS
        .iter()
        .filter_map(|&key| Some((key.to_owned(), decoded.as_object_mut()?.remove(key)?)));
    Some(Value::Object(fields.collect()))
}

/// `OrchestrationV2ThreadVisitJson` decoded then encoded: read as the thread's own fields.
pub(crate) fn thread_visit(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let mut out = Map::new();
    let last_visited_at = match obj.get("lastVisitedAt") {
        None | Some(Value::Null) => Value::Null,
        Some(v) => Value::String(iso_time(v)?),
    };
    out.insert("lastVisitedAt".to_owned(), last_visited_at);
    if let Some(v) = obj.get("opens") {
        out.insert("opens".to_owned(), lenient_opens(v));
    }
    Some(Value::Object(out))
}

/// `OrchestrationV2AppThreadJson` decoded then encoded.
pub(crate) fn app_thread(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;

    let mut out = Map::new();

    out.insert(
        "createdBy".to_owned(),
        literal(obj.get("createdBy")?, CREATED_BY)?,
    );
    out.insert(
        "creationSource".to_owned(),
        literal(obj.get("creationSource")?, CREATION_SOURCE)?,
    );
    out.insert(
        "id".to_owned(),
        Value::String(trimmed_non_empty(obj.get("id")?)?),
    );
    out.insert(
        "projectId".to_owned(),
        Value::String(trimmed_non_empty(obj.get("projectId")?)?),
    );
    out.insert(
        "title".to_owned(),
        Value::String(trimmed_non_empty(obj.get("title")?)?),
    );
    out.insert(
        "providerInstanceId".to_owned(),
        Value::String(crate::payload_scalars::provider_slug(
            obj.get("providerInstanceId")?,
        )?),
    );
    out.insert(
        "modelSelection".to_owned(),
        normalize_model_selection(obj.get("modelSelection")?)?,
    );
    out.insert(
        "runtimeMode".to_owned(),
        literal(obj.get("runtimeMode")?, RUNTIME_MODE)?,
    );
    out.insert(
        "interactionMode".to_owned(),
        literal(obj.get("interactionMode")?, INTERACTION_MODE)?,
    );
    {
        let v = obj.get("branch")?;
        out.insert("branch".to_owned(), nullable_with(v, git_ref_name)?);
    }
    {
        let v = obj.get("worktreePath")?;
        out.insert(
            "worktreePath".to_owned(),
            nullable_with(v, trimmed_non_empty)?,
        );
    }
    if let Some(outer) =
        optional_normalized_nullable(obj, "linkedPullRequest", normalize_linked_pull_request)?
    {
        out.insert("linkedPullRequest".to_owned(), outer);
    }
    if let Some(arr) = obj.get("pullRequests") {
        let items = arr.as_array()?;
        let mut normalized = Vec::with_capacity(items.len());
        for it in items {
            normalized.push(normalize_pull_request_link(it)?);
        }
        out.insert("pullRequests".to_owned(), Value::Array(normalized));
    }
    if let Some(outer) =
        optional_normalized_nullable(obj, "branchPullRequest", normalize_linked_pull_request)?
    {
        out.insert("branchPullRequest".to_owned(), outer);
    }
    if let Some(v) = obj.get("issues") {
        out.insert("issues".to_owned(), normalize_issues(v)?);
    }
    {
        let v = obj.get("activeProviderThreadId")?;
        out.insert(
            "activeProviderThreadId".to_owned(),
            nullable_with(v, trimmed_non_empty)?,
        );
    }
    if let Some(v) = obj.get("historyOrigin") {
        out.insert("historyOrigin".to_owned(), literal(v, HISTORY_ORIGIN)?);
    }
    if let Some(v) = obj.get("linkOrigin") {
        out.insert("linkOrigin".to_owned(), normalize_link_origin(v)?);
    }
    if let Some(v) = obj.get("delegatedFrom") {
        out.insert("delegatedFrom".to_owned(), normalize_delegated_from(v)?);
    }
    if let Some(v) = obj.get("workflowRun") {
        out.insert("workflowRun".to_owned(), normalize_workflow_run(v)?);
    }
    if let Some(v) = obj.get("agentProfileId") {
        out.insert(
            "agentProfileId".to_owned(),
            Value::String(agent_profile_id(v)?),
        );
    }
    out.insert(
        "lineage".to_owned(),
        normalize_lineage(obj.get("lineage")?)?,
    );
    {
        let v = obj.get("forkedFrom")?;
        out.insert("forkedFrom".to_owned(), normalize_forked_from(v)?);
    }
    out.insert(
        "createdAt".to_owned(),
        Value::String(iso_time(obj.get("createdAt")?)?),
    );
    out.insert(
        "updatedAt".to_owned(),
        Value::String(iso_time(obj.get("updatedAt")?)?),
    );
    {
        let v = obj.get("archivedAt")?;
        let normalized = if v.is_null() {
            Value::Null
        } else {
            Value::String(iso_time(v)?)
        };
        out.insert("archivedAt".to_owned(), normalized);
    }
    {
        let normalized = match obj.get("settledOverride") {
            None => Value::Null,
            Some(v) => {
                if v.is_null() {
                    Value::Null
                } else {
                    let s = v.as_str()?;
                    if !matches!(s, "settled" | "active") {
                        return None;
                    }
                    Value::String(s.to_owned())
                }
            }
        };
        out.insert("settledOverride".to_owned(), normalized);
    }
    {
        let normalized = match obj.get("settledAt") {
            None => Value::Null,
            Some(v) => {
                if v.is_null() {
                    Value::Null
                } else {
                    Value::String(iso_time(v)?)
                }
            }
        };
        out.insert("settledAt".to_owned(), normalized);
    }
    for key in ["unsettledAt", "snoozedUntil", "snoozedAt"] {
        if let Some(some) = optional_iso_nullable(obj, key)? {
            out.insert(key.to_owned(), some);
        }
    }
    if let Some(v) = obj.get("snoozedIndefinitely") {
        out.insert("snoozedIndefinitely".to_owned(), Value::Bool(v.as_bool()?));
    }
    if let Some(some) = optional_iso_nullable(obj, "lastSnoozeWakeAt")? {
        out.insert("lastSnoozeWakeAt".to_owned(), some);
    }
    if let Some(some) =
        optional_normalized_nullable(obj, "limitRecovery", normalize_limit_recovery)?
    {
        out.insert("limitRecovery".to_owned(), some);
    }
    if let Some(some) = optional_normalized_nullable(obj, "guestShare", normalize_guest_share)? {
        out.insert("guestShare".to_owned(), some);
    }
    for key in ["pinnedAt", "autoSettleDisabledAt"] {
        if let Some(some) = optional_iso_nullable(obj, key)? {
            out.insert(key.to_owned(), some);
        }
    }
    for key in ["pinOrderKey", "activeOrderKey"] {
        if let Some(some) = optional_string_nullable(obj, key, trimmed_non_empty)? {
            out.insert(key.to_owned(), some);
        }
    }
    if let Some(v) = obj.get("tags") {
        out.insert("tags".to_owned(), stored_tags(v));
    }
    if let Some(v) = obj.get("group") {
        out.insert("group".to_owned(), stored_group(v));
    }
    {
        let normalized = match obj.get("lastVisitedAt") {
            None => Value::Null,
            Some(v) => {
                if v.is_null() {
                    Value::Null
                } else {
                    Value::String(iso_time(v)?)
                }
            }
        };
        out.insert("lastVisitedAt".to_owned(), normalized);
    }
    if let Some(v) = obj.get("opens") {
        out.insert("opens".to_owned(), lenient_opens(v));
    }
    if let Some(some) =
        optional_normalized_nullable(obj, "titleRegeneration", normalize_title_regeneration)?
    {
        out.insert("titleRegeneration".to_owned(), some);
    }
    if let Some(some) = optional_normalized_nullable(
        obj,
        "lastTitleRegeneration",
        normalize_last_title_regeneration,
    )? {
        out.insert("lastTitleRegeneration".to_owned(), some);
    }
    if let Some(v) = obj.get("titleRenamed") {
        let b = v.as_bool()?;
        out.insert("titleRenamed".to_owned(), Value::Bool(b));
    }
    if let Some(v) = obj.get("rollbackRequestId") {
        out.insert(
            "rollbackRequestId".to_owned(),
            Value::String(trimmed_non_empty(v)?),
        );
    }
    if let Some(some) =
        optional_normalized_nullable(obj, "rollbackFailure", normalize_rollback_failure)?
    {
        out.insert("rollbackFailure".to_owned(), some);
    }
    if let Some(some) =
        optional_normalized_nullable(obj, "rollbackUnrestored", normalize_rollback_unrestored)?
    {
        out.insert("rollbackUnrestored".to_owned(), some);
    }
    {
        let v = obj.get("deletedAt")?;
        let normalized = if v.is_null() {
            Value::Null
        } else {
            Value::String(iso_time(v)?)
        };
        out.insert("deletedAt".to_owned(), normalized);
    }

    Some(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const MIN: &str = r#"{"id":"t1","projectId":"p1","title":"First thread","providerInstanceId":"codex","modelSelection":{"instanceId":"codex","model":"gpt-5"},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"activeProviderThreadId":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"},"forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:05:00.000Z","archivedAt":null,"deletedAt":null,"createdBy":"user","creationSource":"web"}"#;

    #[test]
    fn min_cases() {
        let out = decode_thread_payload(MIN).unwrap();
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"createdBy":"user","creationSource":"web","id":"t1","projectId":"p1","title":"First thread","providerInstanceId":"codex","modelSelection":{"instanceId":"codex","model":"gpt-5"},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"activeProviderThreadId":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"},"forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:05:00.000Z","archivedAt":null,"settledOverride":null,"settledAt":null,"lastVisitedAt":null,"deletedAt":null}"#
        );

        let input = MIN.replace(
            r#""archivedAt":null,"deletedAt":null"#,
            r#""archivedAt":"2026-01-08T00:00:00Z","deletedAt":"2026-01-09T00:00:00Z""#,
        );
        let out = decode_thread_payload(&input).unwrap();
        let s = serde_json::to_string(&out).unwrap();
        assert!(s.contains(r#""archivedAt":"2026-01-08T00:00:00.000Z""#));
        assert!(s.contains(r#""deletedAt":"2026-01-09T00:00:00.000Z""#));

        let mut v: Value = serde_json::from_str(MIN).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.insert("tags".to_owned(), Value::String("bad".to_owned()));
        obj.insert(
            "opens".to_owned(),
            serde_json::json!({"openedAt":1,"score":-1,"picks":[]}),
        );
        let out = decode_thread_payload(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"createdBy":"user","creationSource":"web","id":"t1","projectId":"p1","title":"First thread","providerInstanceId":"codex","modelSelection":{"instanceId":"codex","model":"gpt-5"},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"activeProviderThreadId":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"},"forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:05:00.000Z","archivedAt":null,"settledOverride":null,"settledAt":null,"tags":[],"lastVisitedAt":null,"opens":null,"deletedAt":null}"#
        );

        assert_eq!(
            decode_thread_payload(&MIN.replace(r#""title":"First thread""#, r#""title":" ""#)),
            None
        );
        assert_eq!(
            decode_thread_payload(&MIN.replace(r#""createdBy":"user","#, "")),
            None
        );
        assert_eq!(
            decode_thread_payload(&MIN.replace(r#""archivedAt":null"#, r#""archivedAt":"x""#)),
            None
        );
        assert_eq!(decode_thread_payload("not json"), None);
    }

    #[test]
    fn invalid_optional_nullable_fields_propagate() {
        // pinOrderKey 42 invalid -> None (absent would be ok)
        let invalid_pin = MIN.replace(
            r#""archivedAt":null"#,
            r#""pinOrderKey":42,"archivedAt":null"#,
        );
        assert_eq!(decode_thread_payload(&invalid_pin), None);

        // pinOrderKey null is allowed (present as null)
        let null_pin = MIN.replace(
            r#""archivedAt":null"#,
            r#""pinOrderKey":null,"archivedAt":null"#,
        );
        let out = decode_thread_payload(&null_pin).unwrap();
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            serde_json::to_string(&serde_json::json!({
                "createdBy":"user","creationSource":"web","id":"t1","projectId":"p1","title":"First thread","providerInstanceId":"codex",
                "modelSelection":{"instanceId":"codex","model":"gpt-5"},"runtimeMode":"full-access","interactionMode":"default",
                "branch":null,"worktreePath":null,"activeProviderThreadId":null,
                "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"},
                "forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:05:00.000Z",
                "archivedAt":null,"settledOverride":null,"settledAt":null,
                "pinOrderKey":null,"lastVisitedAt":null,"deletedAt":null
            })).unwrap()
        );

        // absent pinOrderKey -> no key in output (already covered by MIN)
        let out = decode_thread_payload(MIN).unwrap();
        assert!(out.get("pinOrderKey").is_none());

        // linkedPullRequest {} invalid -> None
        let invalid_linked = MIN.replace(
            r#""archivedAt":null"#,
            r#""linkedPullRequest":{},"archivedAt":null"#,
        );
        assert_eq!(decode_thread_payload(&invalid_linked), None);

        // linkedPullRequest null -> present as null
        let null_linked = MIN.replace(
            r#""archivedAt":null"#,
            r#""linkedPullRequest":null,"archivedAt":null"#,
        );
        let out = decode_thread_payload(&null_linked).unwrap();
        assert_eq!(out.get("linkedPullRequest"), Some(&Value::Null));

        // linkedPullRequest absent -> absent
        assert!(
            decode_thread_payload(MIN)
                .unwrap()
                .get("linkedPullRequest")
                .is_none()
        );
    }

    #[test]
    fn full_thread() {
        let input = r##"{"createdBy":"agent","creationSource":"mcp","id":"t2","projectId":"p1","title":"  Fix the login bug ","providerInstanceId":"claudeAgent","modelSelection":{"provider":"claudeAgent","model":"claude-opus-4-1","options":{"effort":"high"}},"runtimeMode":"auto-accept-edits","interactionMode":"plan","branch":"feat/login","worktreePath":"C:/w/login","linkedPullRequest":{"projectId":"p1","repository":"o/r","number":40,"url":"https://github.com/o/r/pull/40"},"pullRequests":[{"host":"github.com","repository":"o/r","number":40,"url":"https://github.com/o/r/pull/40","source":"created","linkedAt":"2026-01-02T00:00:00.000Z","snapshot":{"state":"open","title":"Fix login","headBranch":"feat/login","baseBranch":"main","isDraft":false,"updatedAt":null,"syncedAt":"2026-01-02T00:00:00.000Z"},"stack":null,"watch":{"startedAt":"2026-01-02T00:00:00.000Z","headSha":"abc123","failedChecks":[],"passed":false,"passedChecks":[],"remarksThrough":"2026-01-02T00:00:00.000Z","remarkIds":[],"conflicting":false,"wakes":0,"checksPending":true}}],"branchPullRequest":null,"issues":[{"tracker":"github","host":"github.com","scope":"o/r","key":"12","projectId":"p1","url":"https://github.com/o/r/issues/12","source":"manual","linkedAt":"2026-01-01T00:00:00.000Z","displayKey":"#12","title":"Login broken"}],"activeProviderThreadId":"pt-2","historyOrigin":"native","linkOrigin":{"sessionId":"sess-1","label":"Laptop","access":"full-access"},"delegatedFrom":{"environmentId":"env-9","threadId":"rt-1","title":"Remote parent"},"workflowRun":{"environmentId":"env-1","runId":"run-1","workflow":"triage","step":"agent"},"agentProfileId":"reviewer","lineage":{"parentThreadId":"t1","relationshipToParent":"fork","rootThreadId":"t1","sideChat":false},"forkedFrom":{"type":"run","threadId":"t1","runId":"r1"},"createdAt":"2026-01-01T01:00:00Z","updatedAt":"2026-01-03T00:00:00.000+00:00","archivedAt":null,"settledOverride":"settled","settledAt":"2026-01-03T00:00:00.000Z","unsettledAt":null,"snoozedUntil":"2026-02-01T00:00:00.000Z","snoozedAt":"2026-01-03T00:00:00.000Z","snoozedIndefinitely":true,"lastSnoozeWakeAt":null,"limitRecovery":{"runId":"r1","resetAt":"2026-01-04T00:00:00.000Z","autoResume":true},"guestShare":{"id":"gs1","host":"h.example","createdAt":"2026-01-01T00:00:00.000Z","expiresAt":"2026-01-02T00:00:00.000Z","guestName":"Ann","messages":[{"id":"g1","text":"hello","status":"pending","submittedAt":"2026-01-01T02:00:00.000Z"},{"id":"g2","text":"done","status":"sent","submittedAt":"2026-01-01T03:00:00.000Z"}]},"pinnedAt":"2026-01-03T00:00:00.000Z","autoSettleDisabledAt":null,"pinOrderKey":"a0","activeOrderKey":"b1","tags":["bug","ui"],"lastVisitedAt":"2026-01-03T00:00:00.000Z","opens":{"openedAt":1767225600000,"score":1.5,"picks":[{"query":"login","at":1767225600000}]},"titleRegeneration":null,"lastTitleRegeneration":{"status":"renamed","requestId":"c-9","completedAt":"2026-01-01T01:30:00.000Z"},"titleRenamed":true,"rollbackRequestId":"c-7","rollbackFailure":null,"rollbackUnrestored":null,"deletedAt":null,"unknownFutureField":{"a":1}}"##;
        let expected = r##"{"createdBy":"agent","creationSource":"mcp","id":"t2","projectId":"p1","title":"Fix the login bug","providerInstanceId":"claudeAgent","modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-4-1","options":[{"id":"effort","value":"high"}]},"runtimeMode":"auto-accept-edits","interactionMode":"plan","branch":"feat/login","worktreePath":"C:/w/login","linkedPullRequest":{"projectId":"p1","repository":"o/r","number":40,"url":"https://github.com/o/r/pull/40"},"pullRequests":[{"host":"github.com","repository":"o/r","number":40,"url":"https://github.com/o/r/pull/40","source":"created","linkedAt":"2026-01-02T00:00:00.000Z","snapshot":{"state":"open","title":"Fix login","headBranch":"feat/login","baseBranch":"main","isDraft":false,"updatedAt":null,"syncedAt":"2026-01-02T00:00:00.000Z"},"stack":null,"watch":{"startedAt":"2026-01-02T00:00:00.000Z","headSha":"abc123","failedChecks":[],"passed":false,"passedChecks":[],"remarksThrough":"2026-01-02T00:00:00.000Z","remarkIds":[],"conflicting":false,"wakes":0,"checksPending":true}}],"branchPullRequest":null,"issues":[{"tracker":"github","host":"github.com","scope":"o/r","key":"12","projectId":"p1","url":"https://github.com/o/r/issues/12","source":"manual","linkedAt":"2026-01-01T00:00:00.000Z","displayKey":"#12","title":"Login broken"}],"activeProviderThreadId":"pt-2","historyOrigin":"native","linkOrigin":{"sessionId":"sess-1","label":"Laptop","access":"full-access"},"delegatedFrom":{"environmentId":"env-9","threadId":"rt-1","title":"Remote parent"},"workflowRun":{"environmentId":"env-1","runId":"run-1","workflow":"triage","step":"agent"},"agentProfileId":"reviewer","lineage":{"parentThreadId":"t1","relationshipToParent":"fork","rootThreadId":"t1","sideChat":false},"forkedFrom":{"type":"run","threadId":"t1","runId":"r1"},"createdAt":"2026-01-01T01:00:00.000Z","updatedAt":"2026-01-03T00:00:00.000Z","archivedAt":null,"settledOverride":"settled","settledAt":"2026-01-03T00:00:00.000Z","unsettledAt":null,"snoozedUntil":"2026-02-01T00:00:00.000Z","snoozedAt":"2026-01-03T00:00:00.000Z","snoozedIndefinitely":true,"lastSnoozeWakeAt":null,"limitRecovery":{"runId":"r1","resetAt":"2026-01-04T00:00:00.000Z","autoResume":true},"guestShare":{"id":"gs1","host":"h.example","createdAt":"2026-01-01T00:00:00.000Z","expiresAt":"2026-01-02T00:00:00.000Z","guestName":"Ann","messages":[{"id":"g1","text":"hello","status":"pending","submittedAt":"2026-01-01T02:00:00.000Z"},{"id":"g2","text":"done","status":"sent","submittedAt":"2026-01-01T03:00:00.000Z"}]},"pinnedAt":"2026-01-03T00:00:00.000Z","autoSettleDisabledAt":null,"pinOrderKey":"a0","activeOrderKey":"b1","tags":["bug","ui"],"lastVisitedAt":"2026-01-03T00:00:00.000Z","opens":{"openedAt":1767225600000,"score":1.5,"picks":[{"query":"login","at":1767225600000}]},"titleRegeneration":null,"lastTitleRegeneration":{"status":"renamed","requestId":"c-9","completedAt":"2026-01-01T01:30:00.000Z"},"titleRenamed":true,"rollbackRequestId":"c-7","rollbackFailure":null,"rollbackUnrestored":null,"deletedAt":null}"##;
        let out = decode_thread_payload(input).unwrap();
        assert_eq!(serde_json::to_string(&out).unwrap(), expected);
    }
}
