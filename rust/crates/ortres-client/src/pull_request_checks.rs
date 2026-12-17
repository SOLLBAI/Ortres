#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestCheckStatus {
    Pending,
    ActionRequired,
    Success,
    Failure,
    Skipped,
    Neutral,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: PullRequestCheckStatus,
    pub description: Option<String>,
    pub url: Option<String>,
    pub required: Option<bool>,
    pub placeholder: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestChecks {
    pub observed_at: Option<f64>,
    pub state: PullRequestState,
    pub checks: Vec<PullRequestCheck>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestDetailChecks {
    pub observed_at: Option<f64>,
    pub state: PullRequestState,
    pub checks: Vec<PullRequestCheck>,
}

pub fn resolve_pull_request_detail_checks(
    detail: Option<&PullRequestDetailChecks>,
    checks: Option<&PullRequestChecks>,
    checks_are_newer: bool,
) -> Option<PullRequestDetailChecks> {
    let d = detail?;
    let c = match checks {
        Some(v) => v,
        None => return Some(d.clone()),
    };
    let newer = match (c.observed_at, d.observed_at) {
        (Some(co), Some(do_)) => co >= do_,
        _ => checks_are_newer,
    };
    if !newer {
        return Some(d.clone());
    }
    let state = if d.state == PullRequestState::Merged {
        PullRequestState::Merged
    } else {
        c.state
    };
    Some(PullRequestDetailChecks {
        observed_at: d.observed_at,
        state,
        checks: c.checks.clone(),
    })
}

pub fn pull_request_checks_refresh_interval_ms(checks: &[PullRequestCheck]) -> u64 {
    if checks.is_empty() {
        return 45_000;
    }
    if checks.iter().any(|ch| {
        ch.status == PullRequestCheckStatus::Pending
            || ch.status == PullRequestCheckStatus::ActionRequired
    }) {
        45_000
    } else {
        60_000
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn check(name: &str, status: PullRequestCheckStatus) -> PullRequestCheck {
        PullRequestCheck {
            name: name.to_owned(),
            status,
            description: None,
            url: None,
            required: None,
            placeholder: None,
        }
    }

    #[test]
    fn resolve_cases() {
        let original = PullRequestDetailChecks {
            observed_at: None,
            state: PullRequestState::Open,
            checks: vec![
                check("build", PullRequestCheckStatus::Pending),
                check("test", PullRequestCheckStatus::Pending),
            ],
        };
        let fresh = PullRequestChecks {
            observed_at: None,
            state: PullRequestState::Closed,
            checks: vec![
                check("build", PullRequestCheckStatus::Pending),
                check("test", PullRequestCheckStatus::Success),
            ],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&original), Some(&fresh), true),
            Some(PullRequestDetailChecks {
                observed_at: None,
                state: PullRequestState::Closed,
                checks: fresh.checks.clone()
            })
        );
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&original), Some(&fresh), false),
            Some(original.clone())
        );
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&original), None, true),
            Some(original.clone())
        );
        assert_eq!(
            resolve_pull_request_detail_checks(None, Some(&fresh), true),
            None
        );

        let cached = PullRequestDetailChecks {
            observed_at: Some(1000.0),
            state: PullRequestState::Open,
            checks: vec![check("build", PullRequestCheckStatus::Pending)],
        };
        let newer = PullRequestChecks {
            observed_at: Some(2000.0),
            state: PullRequestState::Open,
            checks: vec![check("build", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&cached), Some(&newer), false),
            Some(PullRequestDetailChecks {
                observed_at: Some(1000.0),
                state: PullRequestState::Open,
                checks: vec![check("build", PullRequestCheckStatus::Success)]
            })
        );
        let newer_no_obs = PullRequestChecks {
            observed_at: None,
            state: PullRequestState::Open,
            checks: vec![check("build", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&cached), Some(&newer_no_obs), true),
            Some(PullRequestDetailChecks {
                observed_at: Some(1000.0),
                state: PullRequestState::Open,
                checks: vec![check("build", PullRequestCheckStatus::Success)]
            })
        );
        let refreshed = PullRequestDetailChecks {
            observed_at: Some(3000.0),
            state: PullRequestState::Open,
            checks: vec![check("build", PullRequestCheckStatus::Pending)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&refreshed), Some(&newer), true),
            Some(refreshed.clone())
        );

        let merged = PullRequestDetailChecks {
            observed_at: Some(1000.0),
            state: PullRequestState::Merged,
            checks: vec![],
        };
        let checks = PullRequestChecks {
            observed_at: Some(2000.0),
            state: PullRequestState::Open,
            checks: vec![check("build", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&merged), Some(&checks), true),
            Some(PullRequestDetailChecks {
                observed_at: Some(1000.0),
                state: PullRequestState::Merged,
                checks: vec![check("build", PullRequestCheckStatus::Success)]
            })
        );

        let detail_eq = PullRequestDetailChecks {
            observed_at: Some(1000.0),
            state: PullRequestState::Open,
            checks: vec![check("b", PullRequestCheckStatus::Pending)],
        };
        let checks_eq = PullRequestChecks {
            observed_at: Some(1000.0),
            state: PullRequestState::Closed,
            checks: vec![check("b", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&detail_eq), Some(&checks_eq), false),
            Some(PullRequestDetailChecks {
                observed_at: Some(1000.0),
                state: PullRequestState::Closed,
                checks: vec![check("b", PullRequestCheckStatus::Success)]
            })
        );
        let checks_older = PullRequestChecks {
            observed_at: Some(999.0),
            state: PullRequestState::Closed,
            checks: vec![check("b", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&detail_eq), Some(&checks_older), true),
            Some(detail_eq.clone())
        );
        let detail_none = PullRequestDetailChecks {
            observed_at: None,
            state: PullRequestState::Open,
            checks: vec![],
        };
        let checks_some = PullRequestChecks {
            observed_at: Some(5.0),
            state: PullRequestState::Closed,
            checks: vec![check("b", PullRequestCheckStatus::Success)],
        };
        assert_eq!(
            resolve_pull_request_detail_checks(Some(&detail_none), Some(&checks_some), false),
            Some(detail_none.clone())
        );
    }

    #[test]
    fn interval_cases() {
        assert_eq!(pull_request_checks_refresh_interval_ms(&[]), 45_000);
        assert_eq!(
            pull_request_checks_refresh_interval_ms(&[check("a", PullRequestCheckStatus::Success)]),
            60_000
        );
        assert_eq!(
            pull_request_checks_refresh_interval_ms(&[
                check("a", PullRequestCheckStatus::Success),
                check("b", PullRequestCheckStatus::Pending)
            ]),
            45_000
        );
        assert_eq!(
            pull_request_checks_refresh_interval_ms(&[check(
                "a",
                PullRequestCheckStatus::ActionRequired
            )]),
            45_000
        );
        assert_eq!(
            pull_request_checks_refresh_interval_ms(&[
                check("a", PullRequestCheckStatus::Failure),
                check("b", PullRequestCheckStatus::Skipped)
            ]),
            60_000
        );
    }
}
