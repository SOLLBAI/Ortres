use std::collections::HashSet;

pub mod tag_names;

pub const PULL_REQUEST_WATCH_WAKE_LIMIT: usize = 10;
pub const PULL_REQUEST_WATCH_NO_CHECKS_MS: u64 = 15 * 60_000;

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: String,
    pub required: Option<bool>,
    pub url: Option<String>,
    pub placeholder: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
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

#[derive(Debug, Clone, PartialEq)]
pub struct Author {
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThreadPullRequestWatch {
    pub started_at: String,
    pub head_sha: Option<String>,
    pub failed_checks: Vec<String>,
    pub passed: bool,
    pub passed_checks: Vec<String>,
    pub owed_checks: Option<Vec<String>>,
    pub awaiting_approval: Option<Vec<String>>,
    pub approval_announced: Option<bool>,
    pub remarks_through: String,
    pub remark_ids: Vec<String>,
    pub conflicting: bool,
    pub rebase_required: Option<bool>,
    pub merge_queue_removal_id: Option<Option<String>>,
    pub wakes: usize,
    pub awaiting_baseline: Option<String>,
    pub checks_awaited_since: Option<Option<String>>,
    pub checks_pending: Option<bool>,
    pub until: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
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
        minutes: usize,
    },
    Conflicting,
    NeedsRebase,
    MergeQueueRemoved {
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestWatchReport {
    pub changes: Vec<PullRequestWatchChange>,
    pub next: ThreadPullRequestWatch,
    pub exhausted: bool,
}

fn is_failed_check(check: &PullRequestCheck) -> bool {
    check.status == "failure" || check.status == "cancelled"
}

fn workflow_run_of(url: Option<&str>) -> Option<String> {
    let url = url?;
    let lower = url.to_lowercase();
    if let Some(pos) = lower.find("/actions/runs/") {
        let after = &url[pos + "/actions/runs/".len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(format!("{}/actions/runs/{}", &url[..pos], digits));
        }
    }
    None
}

fn approval_key(check: &PullRequestCheck) -> String {
    if let Some(run) = workflow_run_of(check.url.as_deref()) {
        run
    } else {
        check.name.clone()
    }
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

fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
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

fn skip_js_whitespace(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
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

#[derive(Debug, Clone)]
pub struct Capabilities {
    pub checks_always_report: bool,
}

#[derive(Debug, Clone)]
pub struct MergeQueueRemoval {
    pub id: String,
    pub reason: Option<String>,
    pub removed_at: String,
}

#[derive(Debug, Clone)]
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

fn parse_iso_millis(s: &str) -> Option<u64> {
    let dt = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    Some((dt.unix_timestamp() * 1000 + dt.millisecond() as i64) as u64)
}

fn format_iso(millis: u64) -> String {
    let dt = time::OffsetDateTime::from_unix_timestamp((millis / 1000) as i64).ok();
    if let Some(dt) = dt {
        let dt = dt.replace_millisecond((millis % 1000) as u16).unwrap_or(dt);
        dt.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "2026-01-01T00:00:00.000Z".to_string())
    } else {
        "2026-01-01T00:00:00.000Z".to_string()
    }
}

pub fn evaluate_pull_request_watch(
    watch: ThreadPullRequestWatch,
    detail: PullRequestDetail,
    remarks: Option<Vec<PullRequestComment>>,
    now: u64,
) -> PullRequestWatchReport {
    let mut changes = Vec::new();
    let head_sha = detail.head_sha.clone().or(watch.head_sha.clone());
    let head_moved = watch.head_sha.is_some() && head_sha != watch.head_sha;
    let checks_baseline = watch.awaiting_baseline.is_some() && !head_moved;

    let mut failed_checks = if head_moved {
        vec![]
    } else {
        watch.failed_checks.clone()
    };
    let mut passed = if head_moved { false } else { watch.passed };
    let mut passed_checks = if head_moved {
        vec![]
    } else {
        watch.passed_checks.clone()
    };
    let mut owed_checks = if head_moved {
        vec![]
    } else {
        watch.owed_checks.clone().unwrap_or_default()
    };
    let owed_before = owed_checks.clone();
    let mut awaiting_approval = if head_moved {
        vec![]
    } else {
        watch.awaiting_approval.clone().unwrap_or_default()
    };
    let mut approval_announced = if head_moved {
        false
    } else {
        watch.approval_announced.unwrap_or(false)
    };
    let mut checks_pending = if head_moved {
        false
    } else {
        watch
            .checks_pending
            .unwrap_or(watch.checks_awaited_since.is_some())
    };
    let unread = detail.checks.iter().any(|c| c.placeholder == Some(true));
    let checks: Vec<PullRequestCheck> = detail
        .checks
        .iter()
        .filter(|c| c.placeholder != Some(true))
        .cloned()
        .collect();
    let failed: Vec<PullRequestCheck> = checks
        .iter()
        .filter(|c| is_failed_check(c))
        .cloned()
        .collect();
    let awaiting: Vec<PullRequestCheck> = checks
        .iter()
        .filter(|c| c.status == "action-required")
        .cloned()
        .collect();
    let failed_before = failed_checks.clone();
    let newly_failed: Vec<PullRequestCheck> = failed
        .iter()
        .filter(|c| !failed_before.contains(&c.name))
        .cloned()
        .collect();

    if !checks.is_empty() {
        checks_pending = checks.iter().any(|c| c.status == "pending")
            || (checks_baseline && unread && watch.checks_pending == Some(true));
        if !newly_failed.is_empty() && (!checks_baseline || watch.checks_pending == Some(true)) {
            changes.push(PullRequestWatchChange::ChecksFailed {
                failed: newly_failed.clone(),
            });
        }
        if !approval_announced && !awaiting.is_empty() {
            if !checks_baseline {
                changes.push(PullRequestWatchChange::ChecksAwaitingApproval {
                    checks: awaiting.clone(),
                });
            }
            approval_announced = true;
        }
        failed_checks = failed.iter().map(|c| c.name.clone()).collect();

        let awaiting_now: Vec<String> = {
            let mut set = HashSet::new();
            let mut v = Vec::new();
            for c in &awaiting {
                let k = approval_key(c);
                if set.insert(k.clone()) {
                    v.push(k);
                }
            }
            v
        };

        let name_unfinished = |name: &str| -> bool {
            let matching: Vec<&PullRequestCheck> =
                checks.iter().filter(|c| c.name == name).collect();
            matching.is_empty()
                || matching
                    .iter()
                    .any(|c| c.status == "pending" || c.status == "action-required")
        };

        let jobs_pending = checks.iter().any(|c| {
            c.status == "pending"
                && (c.url.is_none() || workflow_run_of(c.url.as_deref()).is_some())
        });

        let finished: HashSet<String> = if jobs_pending {
            HashSet::new()
        } else {
            checks
                .iter()
                .filter(|c| c.status != "action-required" && c.status != "pending")
                .filter_map(|c| workflow_run_of(c.url.as_deref()))
                .collect()
        };

        let mut new_awaiting = awaiting_now.clone();
        for key in awaiting_approval.iter() {
            if awaiting_now.contains(key) {
                continue;
            }
            let keep = if key.contains("/actions/runs/") {
                !finished.contains(key)
            } else {
                name_unfinished(key)
            };
            if keep {
                new_awaiting.push(key.clone());
            }
        }
        awaiting_approval = new_awaiting;
    }

    let required: Vec<PullRequestCheck> = checks
        .iter()
        .filter(|c| c.required == Some(true))
        .cloned()
        .collect();
    let gate: Vec<PullRequestCheck> = if !required.is_empty() {
        required.clone()
    } else {
        checks.clone()
    };
    let passed_now = awaiting_approval.is_empty()
        && gate
            .iter()
            .all(|c| c.status != "pending" && !is_failed_check(c));

    if !checks.is_empty() && !(unread && passed_now) {
        let gate_names: Vec<String> = gate.iter().map(|c| c.name.clone()).collect();
        let told = if passed && passed_checks.is_empty() {
            gate_names.clone()
        } else {
            passed_checks.clone()
        };
        let gate_grew = !required.is_empty() && gate_names.iter().any(|n| !told.contains(n));
        let owed = if passed_now && passed {
            checks
                .iter()
                .filter(|c| c.required != Some(true) && owed_checks.contains(&c.name))
                .map(|c| c.name.clone())
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        let settled = failed.is_empty()
            && awaiting_approval.is_empty()
            && checks.iter().all(|c| c.status != "pending");
        owed_checks = owed.clone();
        if passed_now && (!passed || gate_grew) {
            if !checks_baseline || (watch.checks_pending == Some(true) && settled) {
                changes.push(PullRequestWatchChange::ChecksPassed {
                    count: gate.len(),
                    required: !required.is_empty(),
                });
            }
            owed_checks = if !required.is_empty() {
                checks
                    .iter()
                    .filter(|c| c.required != Some(true) && c.status == "pending")
                    .map(|c| c.name.clone())
                    .collect()
            } else {
                vec![]
            };
        } else if settled && !owed.is_empty() {
            changes.push(PullRequestWatchChange::ChecksPassed {
                count: checks.len(),
                required: false,
            });
            owed_checks = vec![];
        } else if gate.iter().any(is_failed_check) {
            let rerun = failed_before
                .iter()
                .any(|name| !failed_checks.contains(name));
            let running = unread
                || !awaiting_approval.is_empty()
                || checks
                    .iter()
                    .any(|c| c.status == "pending" || c.status == "action-required");
            if running {
                if !owed_before.is_empty() || rerun || !newly_failed.is_empty() {
                    owed_checks = failed_checks.clone();
                }
            } else if !owed_before.is_empty() || rerun {
                changes.push(PullRequestWatchChange::ChecksFinished {
                    passed: checks.iter().filter(|c| c.status == "success").count(),
                    failing: failed.clone(),
                });
            }
        }
        passed = passed_now;
        passed_checks = if passed_now { gate_names } else { vec![] };
    }

    let awaited_before: Option<String> =
        if head_moved || watch.awaiting_baseline.as_deref() == Some("all") {
            Some(format_iso(now))
        } else {
            watch.checks_awaited_since.clone().flatten()
        };
    let mut checks_awaited_since: Option<Option<String>> = if !checks.is_empty() {
        Some(None)
    } else if let Some(s) = awaited_before.clone() {
        Some(Some(s))
    } else {
        Some(None)
    };
    let awaited_ms = if let Some(Some(ref s)) = checks_awaited_since {
        if let Some(dt_millis) = parse_iso_millis(s) {
            now.saturating_sub(dt_millis)
        } else {
            0
        }
    } else {
        0
    };
    if !unread && awaited_ms >= PULL_REQUEST_WATCH_NO_CHECKS_MS {
        if detail.capabilities.checks_always_report {
            changes.push(PullRequestWatchChange::NoChecks {
                minutes: (awaited_ms / 60_000) as usize,
            });
        }
        checks_awaited_since = None;
        checks_pending = false;
    } else if checks_awaited_since.is_some() {
        checks_pending = true;
    }

    let own = detail
        .viewer
        .as_ref()
        .or(detail.author.as_ref().map(|a| &a.login))
        .map(|s| s.to_lowercase());
    let through = parse_iso_millis(&watch.remarks_through).unwrap_or(0);
    let active_at = |r: &PullRequestComment| -> u64 {
        if let Some(ref ed) = r.edited_at
            && let Some(m) = parse_iso_millis(ed)
        {
            return m;
        }
        parse_iso_millis(&r.created_at).unwrap_or(0)
    };
    let fresh: Vec<PullRequestComment> = remarks
        .unwrap_or_default()
        .into_iter()
        .filter(|remark| {
            let at = active_at(remark);
            (at > through || (at == through && !watch.remark_ids.contains(&remark.id)))
                && remark.author.as_ref().map(|a| a.login.to_lowercase()) != own
        })
        .collect();
    let actionable: Vec<PullRequestComment> = fresh
        .iter()
        .filter(|r| !is_review_acknowledgement(r))
        .cloned()
        .collect();
    if !actionable.is_empty() {
        changes.push(PullRequestWatchChange::Remarks {
            remarks: actionable.clone(),
        });
    }
    let latest = std::cmp::max(
        through,
        fresh.iter().map(active_at).max().unwrap_or(through),
    );
    let at_latest: Vec<PullRequestComment> = fresh
        .iter()
        .filter(|r| active_at(r) == latest)
        .cloned()
        .collect();
    let remarks_through = if latest == through {
        watch.remarks_through.clone()
    } else {
        at_latest
            .first()
            .map(|r| r.edited_at.clone().unwrap_or_else(|| r.created_at.clone()))
            .unwrap_or_else(|| watch.remarks_through.clone())
    };
    let mut remark_ids = if latest == through {
        watch.remark_ids.clone()
    } else {
        vec![]
    };
    remark_ids.extend(at_latest.iter().map(|r| r.id.clone()));

    let told_conflict = !head_moved && watch.conflicting;
    if watch.awaiting_baseline.as_deref() != Some("all")
        && detail.mergeability == "conflicting"
        && !told_conflict
    {
        changes.push(PullRequestWatchChange::Conflicting);
    }
    let told_rebase = !head_moved && watch.rebase_required == Some(true);
    if watch.awaiting_baseline.as_deref() != Some("all")
        && detail.rebase_required == Some(true)
        && !told_rebase
    {
        changes.push(PullRequestWatchChange::NeedsRebase);
    }
    let rebase_required = detail.rebase_required.or(watch.rebase_required);
    let conflicting = if detail.mergeability == "unknown" {
        told_conflict
    } else {
        detail.mergeability == "conflicting"
    };

    let removal = detail.merge_queue_removal;
    let mut merge_queue_removal_id = watch.merge_queue_removal_id.clone();
    if let Some(ref rem) = removal {
        if rem.reason.as_deref() != Some("merged")
            && rem.id
                != watch
                    .merge_queue_removal_id
                    .clone()
                    .flatten()
                    .unwrap_or_default()
        {
            let should_wake = if watch.merge_queue_removal_id.is_some() {
                true
            } else {
                let removed_at = parse_iso_millis(&rem.removed_at).unwrap_or(0);
                let started_at = parse_iso_millis(&watch.started_at).unwrap_or(0);
                removed_at >= (started_at / 1000) * 1000
            };
            if should_wake {
                changes.push(PullRequestWatchChange::MergeQueueRemoved {
                    reason: rem.reason.clone(),
                });
            }
        }
        merge_queue_removal_id = Some(Some(rem.id.clone()));
    }

    let comments_only = !changes.is_empty()
        && changes
            .iter()
            .all(|c| matches!(c, PullRequestWatchChange::Remarks { .. }));
    let progress = head_moved || (!changes.is_empty() && !comments_only);
    let wakes = if progress { 0 } else { watch.wakes } + if comments_only { 1 } else { 0 };

    PullRequestWatchReport {
        changes,
        next: ThreadPullRequestWatch {
            started_at: watch.started_at.clone(),
            head_sha,
            failed_checks,
            passed,
            passed_checks,
            owed_checks: if owed_checks.is_empty() {
                None
            } else {
                Some(owed_checks)
            },
            awaiting_approval: if awaiting_approval.is_empty() {
                None
            } else {
                Some(awaiting_approval)
            },
            approval_announced: Some(approval_announced),
            remarks_through,
            remark_ids,
            conflicting,
            rebase_required,
            merge_queue_removal_id,
            wakes,
            awaiting_baseline: if checks_baseline
                && (unread || (detail.head_sha.is_none() && checks.is_empty()))
            {
                Some("checks".to_string())
            } else {
                None
            },
            checks_awaited_since,
            checks_pending: Some(checks_pending),
            until: watch.until.clone(),
        },
        exhausted: comments_only && wakes >= PULL_REQUEST_WATCH_WAKE_LIMIT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(_overrides: ThreadPullRequestWatch) -> ThreadPullRequestWatch {
        ThreadPullRequestWatch {
            started_at: "2026-10-02T12:00:00.000Z".to_string(),
            head_sha: None,
            failed_checks: vec![],
            passed: false,
            passed_checks: vec![],
            owed_checks: None,
            awaiting_approval: None,
            approval_announced: None,
            remarks_through: "2026-10-02T12:00:00.000Z".to_string(),
            remark_ids: vec![],
            conflicting: false,
            rebase_required: None,
            merge_queue_removal_id: None,
            wakes: 0,
            awaiting_baseline: None,
            checks_awaited_since: None,
            checks_pending: None,
            until: None,
        }
    }

    fn check(name: &str, status: &str) -> PullRequestCheck {
        PullRequestCheck {
            name: name.to_string(),
            status: status.to_string(),
            required: None,
            url: Some(format!("https://ci.example/{}", name)),
            placeholder: None,
        }
    }

    fn detail(_overrides: PullRequestDetail) -> PullRequestDetail {
        PullRequestDetail {
            capabilities: Capabilities {
                checks_always_report: true,
            },
            head_sha: Some("aaaaaaaaaa".to_string()),
            checks: vec![check("lint", "success"), check("test", "pending")],
            mergeability: "mergeable".to_string(),
            viewer: Some("agent-user".to_string()),
            author: Some(Author {
                login: "agent-user".to_string(),
            }),
            rebase_required: None,
            merge_queue_removal: None,
        }
    }

    #[test]
    fn reports_required_rebase_once() {
        let blocked = PullRequestDetail {
            head_sha: Some("aaaaaaaaaa".to_string()),
            checks: vec![check("test", "pending")],
            mergeability: "unknown".to_string(),
            rebase_required: Some(true),
            ..detail(PullRequestDetail {
                capabilities: Capabilities {
                    checks_always_report: true,
                },
                head_sha: Some("aaaaaaaaaa".to_string()),
                checks: vec![check("test", "pending")],
                mergeability: "unknown".to_string(),
                viewer: Some("agent-user".to_string()),
                author: Some(Author {
                    login: "agent-user".to_string(),
                }),
                rebase_required: Some(true),
                merge_queue_removal: None,
            })
        };
        let first =
            evaluate_pull_request_watch(watch(Default::default()), blocked.clone(), None, 0);
        assert!(
            first
                .changes
                .iter()
                .any(|c| matches!(c, PullRequestWatchChange::NeedsRebase))
        );
    }

    #[test]
    fn review_acknowledgement_handles_long_multibyte_body() {
        let body = format!("{}{}", "é".repeat(499), "😀".repeat(600));
        assert!(body.chars().count() > 1000);
        assert!(!body.is_char_boundary(1000));
        let remark = PullRequestComment {
            id: "remark-1".to_string(),
            author: Some(Author {
                login: "coderabbitai[bot]".to_string(),
            }),
            body,
            created_at: "2026-10-02T12:00:00.000Z".to_string(),
            edited_at: None,
            url: None,
            path: None,
            review_state: None,
        };
        assert!(!is_review_acknowledgement(&remark));
    }

    fn coderabbit_remark(body: &str) -> PullRequestComment {
        PullRequestComment {
            id: "remark-ack".to_string(),
            author: Some(Author {
                login: "coderabbitai[bot]".to_string(),
            }),
            body: body.to_string(),
            created_at: "2026-10-02T12:00:00.000Z".to_string(),
            edited_at: None,
            url: None,
            path: None,
            review_state: None,
        }
    }

    #[test]
    fn review_acknowledgement_requires_ordered_coderabbit_structure() {
        let prefix = "<!-- This is an auto-generated reply by CodeRabbit -->";
        assert!(is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\n<summary>Actions performed</summary>\n<dl>\n<dd>\n<br>\nFull review triggered."
        ))));
        assert!(is_review_acknowledgement(&coderabbit_remark(&format!(
            "junk {prefix}<summary> Action performed</summary> Review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\nFull review triggered. <summary>Actions performed</summary>"
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\n<summary>Actions performed</summary>\nfull review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\n<Summary>Actions performed</Summary> Full review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\n<summary>Note: Actions performed</summary> Full review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\n<summary>Actions performed</summary> <dl><br><dd>Review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}\nActions performed <summary>Full review triggered.</summary>"
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(
            "<summary>Actions performed</summary> Full review triggered."
        )));
        assert!(is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}<summary>\u{0345}Actions performed</summary> Review triggered."
        ))));
        assert!(!is_review_acknowledgement(&coderabbit_remark(&format!(
            "{prefix}<summary>αActions performed</summary> Review triggered."
        ))));
    }
}
