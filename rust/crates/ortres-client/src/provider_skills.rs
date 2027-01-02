//! The skills and commands a provider offers in a folder, and when to ask the server to look
//! again. From `packages/client-runtime/src/providerSkills.ts` and
//! `apps/web/src/providerSkillSearch.ts`. Providers are `ServerProvider` values as received.

use crate::issue_list::parse_iso_millis;
use ortres_shared::composer_trigger::currency_symbol_len;
use ortres_shared::inline_skills::format_provider_skill_display_name;
use ortres_shared::js_text::js_trim;
use ortres_shared::search_ranking::{
    QueryMatchInput, RankedSearchResult, insert_ranked_search_result, normalize_search_query,
    score_query_match,
};
use serde_json::Value;
use std::collections::HashSet;

/// `PROVIDER_WORKSPACE_SNAPSHOT_TTL_MS`
const SNAPSHOT_TTL_MS: i64 = 5 * 60_000;
const RETRY_COOLDOWN_MS: i64 = 10_000;
/// A folder that never scans, such as a deleted worktree, would otherwise retry forever.
const MAX_ATTEMPTS: u32 = 3;

pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn is_true(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The provider of a `ServerConfig` with this instance id.
pub fn find_provider<'a>(config: &'a Value, instance_id: &str) -> Option<&'a Value> {
    list(config, "providers").find(|provider| text(provider, "instanceId") == Some(instance_id))
}

/// `resolveProviderWorkspaceSnapshot`
pub fn workspace_snapshot<'a>(provider: &'a Value, cwd: &str) -> Option<&'a Value> {
    list(provider, "workspaceSnapshots").find(|snapshot| text(snapshot, "cwd") == Some(cwd))
}

pub fn is_pending(snapshot: &Value) -> bool {
    is_true(snapshot, "slashCommandsPending") || is_true(snapshot, "modelsPending")
}

/// `dedupeProviderSkillsByName` of the skills a person can start: disabled and agent-only ones
/// are left out.
pub fn user_invocable_skills(catalog: &Value) -> Vec<&Value> {
    let mut seen = HashSet::new();
    list(catalog, "skills")
        .filter(|skill| {
            is_true(skill, "enabled") && skill.get("userInvocable") != Some(&Value::Bool(false))
        })
        .filter(|skill| {
            let name = text(skill, "name").unwrap_or_default();
            seen.insert(js_trim(name).to_lowercase())
        })
        .collect()
}

/// `getProviderSlashCommandsForSlashMenu`: a skill the menu shows hides the command it doubles.
pub fn slash_commands<'a>(catalog: &'a Value, shown_skills: &[&Value]) -> Vec<&'a Value> {
    let name = |value: &Value| js_trim(text(value, "name").unwrap_or_default()).to_lowercase();
    let skills: HashSet<String> = shown_skills.iter().map(|skill| name(skill)).collect();
    list(catalog, "slashCommands")
        .filter(|command| !skills.contains(&name(command)))
        .collect()
}

/// `providerSkillInstructions`: the Markdown body of a local skill file, without its frontmatter.
/// Missing, truncated or bodyless files cannot be pasted as instructions.
pub fn provider_skill_instructions(file: &Value) -> Option<String> {
    if file.get("exists") == Some(&Value::Bool(false)) || is_true(file, "truncated") {
        return None;
    }
    let contents = file
        .get("contents")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let masked = ortres_shared::markdown_frontmatter::mask_markdown_frontmatter(contents);
    let body = js_trim(&masked).to_owned();
    (!body.is_empty()).then_some(body)
}

pub fn skill_label(skill: &Value) -> String {
    let name = text(skill, "name").unwrap_or_default();
    format_provider_skill_display_name(name, text(skill, "displayName"))
}

/// `ProviderSkillSourceKind`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    App,
    Repo,
    Project,
    Personal,
    System,
    Other,
}

/// `resolveProviderSkillSourceKind`
pub fn skill_source(skill: &Value) -> SkillSource {
    let path = text(skill, "path").unwrap_or_default().replace('\\', "/");
    if path.contains("/.codex/plugins/") || path.contains("/.agents/plugins/") {
        return SkillSource::App;
    }
    match &*js_trim(text(skill, "scope").unwrap_or_default()).to_lowercase() {
        "repo" | "repository" => SkillSource::Repo,
        "project" | "workspace" | "local" => SkillSource::Project,
        "user" | "personal" => SkillSource::Personal,
        "system" => SkillSource::System,
        _ => SkillSource::Other,
    }
}

/// `scoreProviderSkill`; lower is better.
pub fn score_provider_skill(skill: &Value, query: &str) -> Option<i64> {
    let field = |key| text(skill, key).unwrap_or_default().to_lowercase();
    let score = |value: &str, base: i64, step: i64, boundary: bool, fuzzy: Option<i64>, markers| {
        score_query_match(&QueryMatchInput {
            value,
            query,
            exact_base: base,
            prefix_base: Some(base + step),
            boundary_base: boundary.then_some(base + step * 2),
            includes_base: Some(base + if boundary { step * 3 } else { step * 2 }),
            fuzzy_base: fuzzy,
            boundary_markers: markers,
            ignore_position: false,
        })
    };
    let name_markers: &[&str] = &["-", "_", "/"];
    [
        score(&field("name"), 0, 2, true, Some(100), Some(name_markers)),
        score(
            &skill_label(skill).to_lowercase(),
            1,
            2,
            true,
            Some(110),
            None,
        ),
        score(&field("shortDescription"), 20, 2, true, None, None),
        score(&field("description"), 30, 2, true, None, None),
        score(&field("scope"), 40, 2, false, None, None),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// `searchProviderSkills`, for skills from [`user_invocable_skills`].
pub fn search_provider_skills<'a>(skills: Vec<&'a Value>, query: &str) -> Vec<&'a Value> {
    let mut query = js_trim(query);
    while let Some(symbol) = currency_symbol_len(query) {
        query = &query[symbol..];
    }
    let query = normalize_search_query(query, None);
    if query.is_empty() {
        return skills;
    }
    let mut ranked = Vec::new();
    for skill in skills {
        let Some(score) = score_provider_skill(skill, &query) else {
            continue;
        };
        let name = text(skill, "name").unwrap_or_default();
        let candidate = RankedSearchResult {
            item: skill,
            score,
            tie_breaker: format!("{}\0{name}", skill_label(skill).to_lowercase()),
        };
        insert_ranked_search_result(&mut ranked, candidate, usize::MAX);
    }
    ranked.into_iter().map(|entry| entry.item).collect()
}

/// `ProviderWorkspaceSnapshotRefreshState`, for one provider and folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotRefresh {
    requested_at: Option<i64>,
    retry_not_before: Option<i64>,
    failed_attempts: u32,
    had_snapshot: bool,
    pending: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Ask the server to scan; [`SnapshotRefresh::finish`] takes this time.
    Refresh(i64),
    /// Look again at this time.
    RecheckAt(i64),
    Rest,
}

impl SnapshotRefresh {
    /// `planProviderWorkspaceSnapshotRefresh`
    /// `snapshot` is the one held for the folder.
    pub fn plan(&mut self, snapshot: Option<&Value>, now: i64) -> Plan {
        let pending = snapshot.is_some_and(is_pending);
        let complete = snapshot.is_some() && !pending;
        let expired = |at: i64| now - at >= SNAPSHOT_TTL_MS;
        let current = complete
            && snapshot
                .and_then(|snapshot| parse_iso_millis(text(snapshot, "checkedAt")?))
                .is_some_and(|checked_at| !expired(checked_at));
        // Losing a snapshot lifts both waits, so the scan happens at once.
        if self.had_snapshot && !complete {
            *self = Self::default();
        }
        self.retry_not_before.take_if(|retry| now >= *retry);
        if self.requested_at.is_some_and(expired) {
            self.failed_attempts = 0;
        }
        self.had_snapshot = complete;
        self.pending = pending;
        if self.requested_at.is_none_or(expired) && !current && self.retry_not_before.is_none() {
            self.requested_at = Some(now);
            return Plan::Refresh(now);
        }
        match self.retry_not_before.filter(|_| pending) {
            Some(retry) => Plan::RecheckAt(retry),
            None => Plan::Rest,
        }
    }

    /// Takes the answer to the request made at `requested_at`: whether it brought a complete
    /// snapshot. After the last attempt only the TTL, or a lost snapshot, lets another through.
    pub fn finish(&mut self, requested_at: i64, refreshed: bool, now: i64) {
        if refreshed || self.requested_at != Some(requested_at) {
            return;
        }
        self.failed_attempts += 1;
        if self.failed_attempts < MAX_ATTEMPTS {
            self.requested_at = None;
            self.retry_not_before = Some(now + RETRY_COOLDOWN_MS);
        }
    }

    /// `isProviderWorkspaceSnapshotScanning`: skills and commands may still arrive.
    pub fn is_scanning(&self) -> bool {
        (self.requested_at.is_some() || self.pending)
            && !self.had_snapshot
            && self.failed_attempts < MAX_ATTEMPTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z

    fn skill(name: &str, more: Value) -> Value {
        let mut skill =
            json!({"name": name, "path": format!("/tmp/{name}/SKILL.md"), "enabled": true});
        if let (Some(skill), Value::Object(more)) = (skill.as_object_mut(), more) {
            skill.extend(more);
        }
        skill
    }

    fn found(skills: Vec<Value>, query: &str) -> Vec<String> {
        let catalog = json!({"skills": skills});
        search_provider_skills(user_invocable_skills(&catalog), query)
            .into_iter()
            .map(|skill| text(skill, "path").unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn local_skill_instructions_mask_frontmatter_and_skip_missing_or_truncated() {
        let file = json!({ "exists": true, "truncated": false,
            "contents": "---\nname: review\n---\n\nReview the change.\n" });
        assert_eq!(
            provider_skill_instructions(&file).as_deref(),
            Some("Review the change.")
        );
        assert_eq!(
            provider_skill_instructions(&json!({ "exists": false, "contents": "Body" })),
            None
        );
        assert_eq!(
            provider_skill_instructions(&json!({ "truncated": true, "contents": "Body" })),
            None
        );
    }

    #[test]
    fn searches_with_any_currency_prefix() {
        for prefix in ["$", "€", "£", "¥", "₹", "₩", "₿", "𑿝"] {
            let found = found(vec![skill("review", json!({}))], &format!("{prefix}review"));
            assert_eq!(found, ["/tmp/review/SKILL.md"]);
        }
    }

    #[test]
    fn ranks_abbreviations() {
        let skills = vec![
            skill("gh-fix-ci", json!({"displayName": "Gh Fix Ci"})),
            skill("github", json!({"displayName": "Github"})),
            skill("agent-browser", json!({"displayName": "Agent Browser"})),
        ];
        assert_eq!(found(skills, "gfc"), ["/tmp/gh-fix-ci/SKILL.md"]);
    }

    #[test]
    fn offers_the_first_enabled_skill_of_each_name() {
        let skills = vec![
            skill("audit", json!({"path": "/off", "enabled": false})),
            skill("audit", json!({"path": "/first"})),
            skill("browser", json!({"path": "/browser"})),
            skill(" Audit", json!({"path": "/second"})),
            skill("agent-only", json!({"userInvocable": false})),
        ];
        assert_eq!(found(skills, ""), ["/first", "/browser"]);
    }

    #[test]
    fn a_shown_skill_hides_the_command_it_doubles() {
        let catalog = json!({"skills": [skill("review", json!({}))],
            "slashCommands": [{"name": "Review"}, {"name": "context"}]});
        let skills = user_invocable_skills(&catalog);
        let names = |skills: &[&Value]| -> Vec<String> {
            let commands = slash_commands(&catalog, skills);
            let names = commands.iter().filter_map(|command| text(command, "name"));
            names.map(str::to_owned).collect()
        };
        assert_eq!(names(&skills), ["context"]);
        assert_eq!(names(&[]), ["Review", "context"]);
    }

    #[test]
    fn names_where_a_skill_comes_from() {
        let source = |path, scope| skill_source(&json!({"path": path, "scope": scope}));
        assert_eq!(
            source("C:\\u\\.codex\\plugins\\x", "user"),
            SkillSource::App
        );
        assert_eq!(source("/x", " Repo "), SkillSource::Repo);
        assert_eq!(source("/x", "local"), SkillSource::Project);
        assert_eq!(source("/x", "user"), SkillSource::Personal);
        assert_eq!(source("/x", "admin"), SkillSource::Other);
    }

    fn snapshot(checked_at: &str, pending: bool) -> Value {
        json!({"cwd": "/w", "checkedAt": checked_at, "slashCommandsPending": pending})
    }

    #[test]
    fn scans_a_missing_snapshot_once_until_its_time_is_up() {
        let mut state = SnapshotRefresh::default();
        assert_eq!(state.plan(None, NOW), Plan::Refresh(NOW));
        assert!(state.is_scanning());
        assert_eq!(state.plan(None, NOW + 1), Plan::Rest);
        let later = NOW + SNAPSHOT_TTL_MS;
        assert_eq!(state.plan(None, later), Plan::Refresh(later));
    }

    #[test]
    fn leaves_a_current_snapshot_alone_until_it_ages() {
        let mut state = SnapshotRefresh::default();
        let current = snapshot("2026-01-01T00:00:00.000Z", false);
        assert_eq!(state.plan(Some(&current), NOW + 1), Plan::Rest);
        assert!(!state.is_scanning());
        let later = NOW + SNAPSHOT_TTL_MS;
        assert_eq!(state.plan(Some(&current), later), Plan::Refresh(later));
    }

    #[test]
    fn retries_a_failed_scan_after_a_pause_and_gives_up_after_three() {
        let mut state = SnapshotRefresh::default();
        let pending = snapshot("2026-01-01T00:00:00.000Z", true);
        let mut now = NOW;
        for attempt in 1..=3 {
            assert_eq!(state.plan(Some(&pending), now), Plan::Refresh(now));
            state.finish(now, false, now);
            let next = state.plan(Some(&pending), now + 1);
            if attempt < 3 {
                assert_eq!(next, Plan::RecheckAt(now + RETRY_COOLDOWN_MS));
                assert!(state.is_scanning());
            } else {
                assert_eq!(next, Plan::Rest);
                assert!(!state.is_scanning());
            }
            now += RETRY_COOLDOWN_MS;
        }
    }

    #[test]
    fn scans_at_once_when_the_server_drops_the_snapshot() {
        let mut state = SnapshotRefresh::default();
        let old = snapshot("2025-01-01T00:00:00.000Z", false);
        assert_eq!(state.plan(Some(&old), NOW), Plan::Refresh(NOW));
        assert_eq!(state.plan(Some(&old), NOW + 1), Plan::Rest);
        assert_eq!(state.plan(None, NOW + 2), Plan::Refresh(NOW + 2));
    }
}
