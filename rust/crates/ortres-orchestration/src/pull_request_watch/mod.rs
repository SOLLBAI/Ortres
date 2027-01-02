//! Ports `orchestration-v2/pullRequestWatch.ts`: what a read of a watched pull request changes, and
//! the wake that tells its thread.

use std::collections::HashSet;

use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::is_js_space;
use ortres_store::payload_scalars::format_iso_millis;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, number, text};

pub mod tag_names;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

/// Bounds consecutive comment-only wakes to stop bot reply loops; check, conflict, or push news
/// resets it.
pub const PULL_REQUEST_WATCH_WAKE_LIMIT: i64 = 10;
/// How long a head may go without any check before the agent is told none reported.
pub const PULL_REQUEST_WATCH_NO_CHECKS_MS: i64 = 15 * 60_000;
const MINUTE_MS: i64 = 60_000;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: String,
    pub required: Option<bool>,
    pub url: Option<String>,
    pub placeholder: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestComment {
    pub id: String,
    pub author: Option<Author>,
    pub body: String,
    pub created_at: String,
    pub edited_at: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    pub review_state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Author {
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PullRequestWatchChange {
    ChecksFailed {
        failed: Vec<PullRequestCheck>,
    },
    ChecksPassed {
        count: usize,
        required: bool,
    },
    ChecksFinished {
        passed: usize,
        failing: Vec<PullRequestCheck>,
    },
    ChecksAwaitingApproval {
        checks: Vec<PullRequestCheck>,
    },
    Remarks {
        remarks: Vec<PullRequestComment>,
    },
    NoChecks {
        minutes: i64,
    },
    Conflicting,
    NeedsRebase,
    MergeQueueRemoved {
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestWatchReport {
    pub changes: Vec<PullRequestWatchChange>,
    /// A `ThreadPullRequestWatch`.
    pub next: Value,
    pub exhausted: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub checks_always_report: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeQueueRemoval {
    pub id: String,
    pub reason: Option<String>,
    pub removed_at: String,
}

/// The fields of `PullRequestDetail` that the evaluation reads.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestDetail {
    pub capabilities: Capabilities,
    pub head_sha: Option<String>,
    pub checks: Vec<PullRequestCheck>,
    pub mergeability: String,
    pub viewer: Option<String>,
    pub author: Option<Author>,
    pub rebase_required: Option<bool>,
    pub merge_queue_removal: Option<MergeQueueRemoval>,
}

fn is_failed_check(check: &PullRequestCheck) -> bool {
    check.status == "failure" || check.status == "cancelled"
}

fn is_pending(check: &PullRequestCheck) -> bool {
    check.status == "pending"
}

fn is_awaiting(check: &PullRequestCheck) -> bool {
    check.status == "action-required"
}

/// `/^.*\/actions\/runs\/\d+/`. A GitHub Actions job's URL extends its workflow run's URL; their
/// names need not match.
fn workflow_run_of(url: &str) -> Option<&str> {
    const RUNS: &str = "/actions/runs/";
    let line = url
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default();
    line.rmatch_indices(RUNS).find_map(|(index, _)| {
        let id = index + RUNS.len();
        let digits = line[id..].bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then(|| &line[..id + digits])
    })
}

fn run_of_check(check: &PullRequestCheck) -> Option<&str> {
    workflow_run_of(check.url.as_deref()?)
}

fn approval_key(check: &PullRequestCheck) -> &str {
    run_of_check(check).unwrap_or(&check.name)
}

fn first_utf16_units(text: &str, limit: usize) -> &str {
    let mut units = 0usize;
    let mut end = 0usize;
    for (index, character) in text.char_indices() {
        let next = units + character.len_utf16();
        if next > limit {
            break;
        }
        units = next;
        end = index + character.len_utf8();
    }
    &text[..end]
}

const REVIEW_ACKNOWLEDGEMENT_PREFIX: &str =
    "<!-- This is an auto-generated reply by CodeRabbit -->";

fn skip_js_whitespace(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

fn is_unicode_letter(ch: char) -> bool {
    matches!(
        unicode_general_category::get_general_category(ch),
        unicode_general_category::GeneralCategory::UppercaseLetter
            | unicode_general_category::GeneralCategory::LowercaseLetter
            | unicode_general_category::GeneralCategory::TitlecaseLetter
            | unicode_general_category::GeneralCategory::ModifierLetter
            | unicode_general_category::GeneralCategory::OtherLetter
    )
}

fn matches_after_summary(after_summary: &str) -> bool {
    let action = after_summary.trim_start_matches(|ch: char| !is_unicode_letter(ch) && ch != '<');
    let action = action
        .strip_prefix("Actions performed")
        .or_else(|| action.strip_prefix("Action performed"));
    let Some(rest) = action else {
        return false;
    };
    let Some(rest) = rest.strip_prefix("</summary>") else {
        return false;
    };
    let rest = skip_js_whitespace(rest);
    let rest = if rest.starts_with("<dl>") {
        let Some(rest) = rest.strip_prefix("<dl>") else {
            return false;
        };
        let rest = skip_js_whitespace(rest);
        let Some(rest) = rest.strip_prefix("<dd>") else {
            return false;
        };
        let rest = skip_js_whitespace(rest);
        let Some(rest) = rest.strip_prefix("<br>") else {
            return false;
        };
        skip_js_whitespace(rest)
    } else {
        rest
    };
    rest.starts_with("Full review triggered.") || rest.starts_with("Review triggered.")
}

fn is_review_acknowledgement(remark: &PullRequestComment) -> bool {
    let author = match &remark.author {
        Some(a) => {
            let login = a.login.to_lowercase();
            match login.strip_suffix("[bot]") {
                Some(stripped) => stripped.to_owned(),
                None => login,
            }
        }
        None => return false,
    };
    if author != "coderabbitai" {
        return false;
    }
    let body_slice = first_utf16_units(&remark.body, 1000);
    let Some(prefix_index) = body_slice.find(REVIEW_ACKNOWLEDGEMENT_PREFIX) else {
        return false;
    };
    let mut search = prefix_index + REVIEW_ACKNOWLEDGEMENT_PREFIX.len();
    while let Some(relative) = body_slice[search..].find("<summary>") {
        let summary_index = search + relative;
        if matches_after_summary(&body_slice[summary_index + "<summary>".len()..]) {
            return true;
        }
        search = summary_index + 1;
    }
    false
}

fn names<'a>(checks: impl IntoIterator<Item = &'a PullRequestCheck>) -> Vec<String> {
    let names = checks.into_iter().map(|check| check.name.clone());
    names.collect()
}

fn strings(watch: &Value, key: &str) -> Vec<String> {
    let values = list(watch, key).iter().filter_map(Value::as_str);
    values.map(str::to_owned).collect()
}

fn flag(watch: &Value, key: &str) -> bool {
    watch[key] == true
}

/// What the checks of one read say, and what the watch remembers of them.
struct Checks {
    failed: Vec<String>,
    passed: bool,
    passed_names: Vec<String>,
    owed: Vec<String>,
    awaiting_approval: Vec<String>,
    approval_announced: bool,
    pending: bool,
}

impl Checks {
    fn of(watch: &Value, head_moved: bool) -> Self {
        if head_moved {
            return Self {
                failed: Vec::new(),
                passed: false,
                passed_names: Vec::new(),
                owed: Vec::new(),
                awaiting_approval: Vec::new(),
                approval_announced: false,
                pending: false,
            };
        }
        Self {
            failed: strings(watch, "failedChecks"),
            passed: flag(watch, "passed"),
            passed_names: strings(watch, "passedChecks"),
            owed: strings(watch, "owedChecks"),
            awaiting_approval: strings(watch, "awaitingApproval"),
            approval_announced: flag(watch, "approvalAnnounced"),
            // A watch with no answer (saved before the field, or since a push) waits only while
            // the clock of `checksAwaitedSince` runs.
            pending: match watch.get("checksPending") {
                Some(pending) => pending == true,
                None => !watch["checksAwaitedSince"].is_null(),
            },
        }
    }

    /// `is_baseline`: what this read shows was there before the watch. `was_pending`: CI ran at
    /// the start of the watch, or at its last read. `is_unread`: the read of approvals failed,
    /// which cannot establish success or that no checks exist.
    fn read(
        &mut self,
        checks: &[&PullRequestCheck],
        is_baseline: bool,
        was_pending: bool,
        is_unread: bool,
        changes: &mut Vec<PullRequestWatchChange>,
    ) {
        let all = || checks.iter().copied();
        let cloned = |checks: &[&PullRequestCheck]| -> Vec<PullRequestCheck> {
            checks.iter().map(|&check| check.clone()).collect()
        };
        let is_any_pending = all().any(is_pending);
        let failed: Vec<&PullRequestCheck> = all().filter(|check| is_failed_check(check)).collect();
        let newly_failed: Vec<&PullRequestCheck> = failed
            .iter()
            .copied()
            .filter(|check| !self.failed.contains(&check.name))
            .collect();

        // A run awaiting approval waits on a person, like a review, so only running checks count.
        // An unfinished baseline read keeps the seed below for the next one.
        self.pending = is_any_pending || (is_baseline && is_unread && was_pending);
        // The baseline hides failures from before the watch, but CI running at the start can fail
        // before the first read.
        if !newly_failed.is_empty() && (!is_baseline || was_pending) {
            changes.push(PullRequestWatchChange::ChecksFailed {
                failed: cloned(&newly_failed),
            });
        }
        let awaiting: Vec<&PullRequestCheck> = all().filter(|check| is_awaiting(check)).collect();
        if !self.approval_announced && !awaiting.is_empty() {
            if !is_baseline {
                changes.push(PullRequestWatchChange::ChecksAwaitingApproval {
                    checks: cloned(&awaiting),
                });
            }
            self.approval_announced = true;
        }
        let failed_before = std::mem::replace(&mut self.failed, names(failed.iter().copied()));
        self.awaiting_approval = still_awaiting(checks, &awaiting, &self.awaiting_approval);

        let required: Vec<&PullRequestCheck> =
            all().filter(|check| check.required == Some(true)).collect();
        let is_gated = !required.is_empty();
        let gate = if is_gated { &required[..] } else { checks };
        let is_passed = self.awaiting_approval.is_empty()
            && !gate
                .iter()
                .any(|check| is_pending(check) || is_failed_check(check));
        if is_unread && is_passed {
            return;
        }
        let gate_names = names(gate.iter().copied());
        let told = if self.passed && self.passed_names.is_empty() {
            gate_names.clone()
        } else {
            self.passed_names.clone()
        };
        // Required checks can finish between sweeps; detect new names. With no required checks,
        // ignore advisory gate growth.
        let has_gate_grown = is_gated && gate_names.iter().any(|name| !told.contains(name));
        let gate_failed = gate.iter().any(|check| is_failed_check(check));
        let owed_before = std::mem::take(&mut self.owed);
        let optional = || all().filter(|check| check.required != Some(true));
        // Other checks still pending when required ones passed are owed one wake when all settle.
        // Only those are owed, so later advisory churn never wakes. One turned required is gate
        // news.
        let owed = if !gate_failed && !told.is_empty() {
            names(optional().filter(|check| owed_before.contains(&check.name)))
        } else {
            Vec::new()
        };
        let is_settled = failed.is_empty() && self.awaiting_approval.is_empty() && !is_any_pending;
        self.owed = owed.clone();
        if is_passed && (told.is_empty() || has_gate_grown) {
            // CI running at the start that has since settled green is news. The start rollup can be
            // pending only on optional checks, so a passed gate alone is not.
            if !is_baseline || (was_pending && is_settled) {
                changes.push(PullRequestWatchChange::ChecksPassed {
                    count: gate.len(),
                    required: is_gated,
                });
            }
            self.owed = if is_gated {
                names(optional().filter(|check| is_pending(check)))
            } else {
                Vec::new()
            };
        } else if is_settled && !owed.is_empty() {
            changes.push(PullRequestWatchChange::ChecksPassed {
                count: checks.len(),
                required: false,
            });
            self.owed = Vec::new();
        } else if gate_failed {
            // A failed gate never sends the passed wake. A failure seen while other checks still
            // run, or a failed check that ran again, owes one wake once every check has finished.
            // Only whether the list is empty matters here, and the failed checks are never empty.
            let is_owed = !owed_before.is_empty()
                || failed_before.iter().any(|name| !self.failed.contains(name));
            let is_running = is_unread
                || !self.awaiting_approval.is_empty()
                || is_any_pending
                || !awaiting.is_empty();
            if is_running {
                if is_owed || !newly_failed.is_empty() {
                    self.owed.clone_from(&self.failed);
                }
            } else if is_owed {
                changes.push(PullRequestWatchChange::ChecksFinished {
                    passed: all().filter(|check| check.status == "success").count(),
                    failing: cloned(&failed),
                });
            }
        }
        self.passed = is_passed;
        // A pass already told on this head stays told through reruns until a gate check fails.
        self.passed_names = if gate_failed {
            Vec::new()
        } else if !is_passed {
            told
        } else if is_gated {
            gate_names
        } else {
            let mut merged = told;
            for name in gate_names {
                if !merged.contains(&name) {
                    merged.push(name);
                }
            }
            merged
        };
    }
}

/// Approval reads can omit gated runs. Keeps each hold until its jobs finish.
fn still_awaiting(
    checks: &[&PullRequestCheck],
    awaiting: &[&PullRequestCheck],
    held: &[String],
) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for check in awaiting {
        let key = approval_key(check);
        if !keys.iter().any(|known| known == key) {
            keys.push(key.to_owned());
        }
    }
    let is_name_unfinished = |name: &str| {
        let mut matching = checks.iter().filter(|check| check.name == name).peekable();
        matching.peek().is_none() || matching.any(|check| is_pending(check) || is_awaiting(check))
    };
    // GitHub deduplicates jobs across runs, so a visible pending job may hide one in an awaited
    // run. A pending check without a URL could be such a job; one with another host's URL cannot.
    let are_jobs_pending = checks
        .iter()
        .any(|check| is_pending(check) && (check.url.is_none() || run_of_check(check).is_some()));
    let finished: HashSet<&str> = checks
        .iter()
        .filter(|check| !are_jobs_pending && !is_awaiting(check) && !is_pending(check))
        .filter_map(|check| run_of_check(check))
        .collect();
    let held = held.iter().filter(|key| {
        if workflow_run_of(key) == Some(key.as_str()) {
            !finished.contains(key.as_str())
        } else {
            is_name_unfinished(key)
        }
    });
    let kept: Vec<String> = held.filter(|key| !keys.contains(key)).cloned().collect();
    keys.extend(kept);
    keys
}

/// The remarks that nobody was told about.
struct Remarks {
    actionable: Vec<PullRequestComment>,
    through: Value,
    ids: Vec<Value>,
}

fn read_remarks(
    watch: &Value,
    detail: &PullRequestDetail,
    remarks: &[PullRequestComment],
) -> Remarks {
    let own = detail.viewer.as_ref();
    let own = own.or_else(|| detail.author.as_ref().map(|author| &author.login));
    let own = own.map(|login| login.to_lowercase());
    let through = text(watch, "remarksThrough").and_then(date_parse);
    let told = list(watch, "remarkIds");
    let active_at = |remark: &PullRequestComment| {
        let at = remark.edited_at.as_ref().unwrap_or(&remark.created_at);
        date_parse(at)
    };
    // Hosts can stamp remarks to the second, so remarks at the boundary time are told apart by ID.
    let is_fresh = |remark: &&PullRequestComment| {
        let at = active_at(remark);
        let author = remark.author.as_ref();
        at.is_some()
            && (at > through || (at == through && !told.iter().any(|id| *id == remark.id)))
            && author.map(|author| author.login.to_lowercase()) != own
    };
    let fresh: Vec<&PullRequestComment> = remarks.iter().filter(is_fresh).collect();
    let latest = fresh.iter().map(|remark| active_at(remark)).max();
    let latest = latest.map_or(through, |latest| latest.max(through));
    let mut at_latest = fresh
        .iter()
        .filter(|remark| active_at(remark) == latest)
        .peekable();
    let (through, mut ids) = match at_latest.peek() {
        Some(first) if latest != through => {
            let at = first.edited_at.as_ref().unwrap_or(&first.created_at);
            (json!(at), Vec::new())
        }
        _ => (watch["remarksThrough"].clone(), told.to_vec()),
    };
    ids.extend(at_latest.map(|remark| json!(remark.id)));
    let actionable = fresh
        .iter()
        .filter(|remark| !is_review_acknowledgement(remark));
    Remarks {
        actionable: actionable.map(|&remark| remark.clone()).collect(),
        through,
        ids,
    }
}

/// `evaluatePullRequestWatch`. `watch` is a `ThreadPullRequestWatch`; `remarks` is `None` when they
/// were not read whole.
pub fn evaluate_pull_request_watch(
    watch: &Value,
    detail: &PullRequestDetail,
    remarks: Option<&[PullRequestComment]>,
    now: i64,
) -> PullRequestWatchReport {
    let mut changes = Vec::new();
    // A read without a head says nothing about pushes, so it keeps the last known one.
    let head_sha = detail.head_sha.as_deref().or(text(watch, "headSha"));
    let head_moved = !watch["headSha"].is_null() && head_sha != text(watch, "headSha");
    let is_baseline = watch.get("awaitingBaseline").is_some() && !head_moved;
    let is_first_read = watch["awaitingBaseline"] == "all";

    // Hosts can return no checks on read failure; preserve prior state.
    let mut told = Checks::of(watch, head_moved);
    let is_placeholder = |check: &PullRequestCheck| check.placeholder == Some(true);
    let is_unread = detail.checks.iter().any(is_placeholder);
    let checks: Vec<&PullRequestCheck> = detail
        .checks
        .iter()
        .filter(|check| !is_placeholder(check))
        .collect();
    if !checks.is_empty() {
        let was_pending = flag(watch, "checksPending");
        told.read(&checks, is_baseline, was_pending, is_unread, &mut changes);
    }

    // Only a head never read with checks waits for them; a legacy watch's clock starts at its next
    // push. CI can register late on any host, so every host waits, but running out of time is news
    // only where a host always reports checks: elsewhere an empty list can mean there are none.
    let mut checks_awaited_since = if !checks.is_empty() {
        None
    } else if head_moved || is_first_read {
        Some(format_iso_millis(now))
    } else {
        text(watch, "checksAwaitedSince").map(str::to_owned)
    };
    let awaited_ms = checks_awaited_since
        .as_deref()
        .and_then(date_parse)
        .map_or(0, |since| now - since);
    if !is_unread && awaited_ms >= PULL_REQUEST_WATCH_NO_CHECKS_MS {
        if detail.capabilities.checks_always_report == Some(true) {
            let minutes = (awaited_ms + MINUTE_MS / 2) / MINUTE_MS;
            changes.push(PullRequestWatchChange::NoChecks { minutes });
        }
        checks_awaited_since = None;
        told.pending = false;
    } else if checks_awaited_since.is_some() {
        told.pending = true;
    }

    let remarks = read_remarks(watch, detail, remarks.unwrap_or_default());
    if !remarks.actionable.is_empty() {
        changes.push(PullRequestWatchChange::Remarks {
            remarks: remarks.actionable,
        });
    }

    // Like a failed check, a conflict or rebase a push did not resolve is news for the new head.
    let told_conflict = !head_moved && flag(watch, "conflicting");
    let is_conflicting = detail.mergeability == "conflicting";
    if !is_first_read && is_conflicting && !told_conflict {
        changes.push(PullRequestWatchChange::Conflicting);
    }
    let told_rebase = !head_moved && flag(watch, "rebaseRequired");
    if !is_first_read && detail.rebase_required == Some(true) && !told_rebase {
        changes.push(PullRequestWatchChange::NeedsRebase);
    }
    // "unknown" is a host still computing after a push; only a clean answer clears a conflict.
    let conflicting = if detail.mergeability == "unknown" {
        told_conflict
    } else {
        is_conflicting
    };

    // Null records an empty baseline; historical IDs are saved without waking the watch.
    let mut merge_queue_removal_id = watch["mergeQueueRemovalId"].clone();
    if let Some(removal) = &detail.merge_queue_removal {
        if is_removal_news(watch, removal) {
            changes.push(PullRequestWatchChange::MergeQueueRemoved {
                reason: removal.reason.clone(),
            });
        }
        merge_queue_removal_id = json!(removal.id);
    }

    let is_remarks =
        |change: &PullRequestWatchChange| matches!(change, PullRequestWatchChange::Remarks { .. });
    let is_comments_only = !changes.is_empty() && changes.iter().all(is_remarks);
    let is_progress = head_moved || (!changes.is_empty() && !is_comments_only);
    let wakes = if is_progress {
        0
    } else {
        number(watch, "wakes")
    } + i64::from(is_comments_only);
    let mut next = json!({
        "startedAt": watch["startedAt"],
        "headSha": head_sha,
        "failedChecks": told.failed,
        "passed": told.passed,
        "passedChecks": told.passed_names,
        "owedChecks": told.owed,
        "awaitingApproval": told.awaiting_approval,
        "approvalAnnounced": told.approval_announced,
        "remarksThrough": remarks.through,
        "remarkIds": remarks.ids,
        "conflicting": conflicting,
        "mergeQueueRemovalId": merge_queue_removal_id,
        "wakes": wakes,
        "checksAwaitedSince": checks_awaited_since,
        "checksPending": told.pending,
    });
    let rebase_required = detail.rebase_required.map(Value::from);
    if let Some(required) = rebase_required.or_else(|| watch.get("rebaseRequired").cloned()) {
        next["rebaseRequired"] = required;
    }
    // Only a read that cannot be trusted to show the checks leaves the baseline to the next one.
    if is_baseline && (is_unread || (detail.head_sha.is_none() && checks.is_empty())) {
        next["awaitingBaseline"] = json!("checks");
    }
    if let Some(until) = watch.get("until") {
        next["until"] = until.clone();
    }
    PullRequestWatchReport {
        changes,
        next,
        exhausted: is_comments_only && wakes >= PULL_REQUEST_WATCH_WAKE_LIMIT,
    }
}

/// The queue's checks run on a commit of its own, so its head can stay green after the queue drops
/// it. After the first read, IDs avoid comparing the server clock with the host clock. The initial
/// read uses whole seconds to exclude historical removals.
fn is_removal_news(watch: &Value, removal: &MergeQueueRemoval) -> bool {
    // Merging also records a removal, up to a second before the pull request reads as merged.
    if removal.reason.as_deref() == Some("merged") {
        return false;
    }
    if let Some(told) = watch.get("mergeQueueRemovalId") {
        return *told != removal.id;
    }
    let started_at = text(watch, "startedAt").and_then(date_parse);
    let removed_at = date_parse(&removal.removed_at);
    match (removed_at, started_at) {
        (Some(removed_at), Some(started_at)) => removed_at >= started_at.div_euclid(1000) * 1000,
        _ => false,
    }
}
