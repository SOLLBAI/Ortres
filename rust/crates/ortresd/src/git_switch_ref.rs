#![allow(dead_code)]

//! Pure git command building and output parsing for `vcs.switchRef`, `vcs.createRef` and
//! `vcs.init`, ported from `apps/server/src/vcs/GitVcsDriverCore.ts` and
//! `apps/server/src/git/remoteRefs.ts`.
//!
//! Callers probe in this order:
//! 1. `local_exists_args(ref)` and `remote_exists_args(ref)`; exit code 0 means the ref exists.
//! 2. When [`needs_tracking_lookup`] is true, run `tracking_lookup_args()` and, when it exits 0,
//!    set `local_tracking_branch` with `parse_tracking_branch_by_upstream_ref(stdout,
//!    "refs/remotes/<ref>")`.
//! 3. When [`needs_remote_names`] is true, run `remote_names_args()` and compute
//!    `tracked_branch_candidate` with [`tracked_branch_candidate`].
//! 4. When a candidate exists, run `local_exists_args(candidate)`; exit code 0 sets
//!    `candidate_exists`.
//! 5. Pass the facts to [`switch_plan`]. Its `checkout` is run with a final `--`.

use crate::list_refs::{remote_names, trim_ascii};

/// `refuseOptionLikeRefName`: Node's error detail.
pub const OPTION_LIKE_REF_DETAIL: &str = "Ref names cannot start with '-'.";

/// True when `refuseOptionLikeRefName` refuses: starts with '-' and is not exactly "-".
pub fn is_option_like_ref_name(ref_name: &str) -> bool {
    ref_name != "-" && ref_name.starts_with('-')
}

/// `["show-ref", "--verify", "--quiet", "refs/heads/<ref>"]`.
pub fn local_exists_args(ref_name: &str) -> Vec<String> {
    vec![
        "show-ref".to_string(),
        "--verify".to_string(),
        "--quiet".to_string(),
        format!("refs/heads/{ref_name}"),
    ]
}

/// `["show-ref", "--verify", "--quiet", "refs/remotes/<ref>"]`.
pub fn remote_exists_args(ref_name: &str) -> Vec<String> {
    vec![
        "show-ref".to_string(),
        "--verify".to_string(),
        "--quiet".to_string(),
        format!("refs/remotes/{ref_name}"),
    ]
}

/// `["for-each-ref", "--format=%(refname:lstrip=2)\t%(upstream)", "refs/heads"]` (a real tab).
pub fn tracking_lookup_args() -> Vec<String> {
    vec![
        "for-each-ref".to_string(),
        "--format=%(refname:lstrip=2)\t%(upstream)".to_string(),
        "refs/heads".to_string(),
    ]
}

/// `["remote"]`.
pub fn remote_names_args() -> Vec<String> {
    vec!["remote".to_string()]
}

/// `["branch", "--show-current"]`.
pub fn current_branch_args() -> Vec<String> {
    vec!["branch".to_string(), "--show-current".to_string()]
}

/// `parseTrackingBranchByUpstreamRef`.
pub fn parse_tracking_branch_by_upstream_ref(stdout: &str, upstream_ref: &str) -> Option<String> {
    for line in stdout.split('\n') {
        let trimmed = trim_ascii(line);
        if trimmed.is_empty() {
            continue;
        }
        let (branch, rest) = match trimmed.split_once('\t') {
            Some((branch, rest)) => (branch, rest),
            None => (trimmed, ""),
        };
        let upstream = rest.split('\t').next().unwrap_or("");
        if branch.is_empty() || upstream.is_empty() {
            continue;
        }
        if upstream == upstream_ref {
            return Some(branch.to_string());
        }
    }
    None
}

/// `parseRemoteNames`: git order, then a stable sort by length (UTF-16 units), longest first.
pub fn parse_remote_names(stdout: &str) -> Vec<String> {
    let mut names = remote_names(stdout);
    names.sort_by(|left, right| {
        right
            .encode_utf16()
            .count()
            .cmp(&left.encode_utf16().count())
    });
    names
}

/// `parseRemoteRefWithRemoteNames(...)?.branchName`.
pub fn parse_remote_ref_with_remote_names(ref_name: &str, names: &[String]) -> Option<String> {
    let trimmed = trim_ascii(ref_name);
    if trimmed.is_empty() {
        return None;
    }
    for name in names {
        let prefix = format!("{name}/");
        if let Some(branch) = trimmed.strip_prefix(&prefix) {
            return if branch.is_empty() {
                None
            } else {
                Some(branch.to_string())
            };
        }
    }
    None
}

fn derive_local_branch_name_from_remote_ref(ref_name: &str) -> Option<String> {
    let index = ref_name.find('/')?;
    if index == 0 || index + 1 == ref_name.len() {
        return None;
    }
    ref_name.get(index + 1..).map(str::to_string)
}

/// `parseRemoteRefWithRemoteNames(...)?.branchName ?? deriveLocalBranchNameFromRemoteRef(refName)`.
/// `remote_stdout` is the `git remote` stdout, or `None` when it exited non-zero (no remote names).
pub fn tracked_branch_candidate(ref_name: &str, remote_stdout: Option<&str>) -> Option<String> {
    let names = remote_stdout.map(parse_remote_names).unwrap_or_default();
    parse_remote_ref_with_remote_names(ref_name, &names)
        .or_else(|| derive_local_branch_name_from_remote_ref(ref_name))
}

/// The `refName` switchRef returns: `trim_ascii(stdout)`, `None` when empty.
pub fn parse_current_branch(stdout: &str) -> Option<String> {
    let trimmed = trim_ascii(stdout);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// What the probes found. A field is filled only when Node would have run its probe; see the
/// module docs for the order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchFacts {
    pub local_input_exists: bool,
    pub remote_exists: bool,
    pub local_tracking_branch: Option<String>,
    pub tracked_branch_candidate: Option<String>,
    pub candidate_exists: bool,
}

/// Which probe to run next, given the facts so far.
pub fn needs_tracking_lookup(local_input_exists: bool, remote_exists: bool) -> bool {
    remote_exists && !local_input_exists
}

/// Whether the `git remote` probe is needed after the tracking lookup.
pub fn needs_remote_names(
    local_input_exists: bool,
    remote_exists: bool,
    local_tracking_branch: Option<&str>,
) -> bool {
    remote_exists && !local_input_exists && local_tracking_branch.is_none()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackingBranchSteps {
    /// `["branch", "--no-track", "--", <new>, "refs/remotes/<ref>"]`
    pub create: Vec<String>,
    /// `["branch", "--set-upstream-to=refs/remotes/<ref>", "--", <new>]`
    pub set_upstream: Vec<String>,
    /// Run only when `set_upstream` fails: `["update-ref", "-d", "refs/heads/<new>", "refs/remotes/<ref>"]`
    pub undo: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchPlan {
    /// `Some` when Node creates `newTrackingBranch` before the checkout.
    pub tracking_branch: Option<TrackingBranchSteps>,
    /// The checkout argv, ending with `"--"`.
    pub checkout: Vec<String>,
    /// Node's `writesSharedConfig` for the checkout.
    pub writes_shared_config: bool,
}

/// The `checkoutArgs` decision. `Err(OPTION_LIKE_REF_DETAIL)` when the last checkout argument is
/// option-like.
pub fn switch_plan(ref_name: &str, facts: &SwitchFacts) -> Result<SwitchPlan, &'static str> {
    let remote_ref = format!("refs/remotes/{ref_name}");
    let new_tracking_branch = match &facts.tracked_branch_candidate {
        Some(candidate) if !facts.candidate_exists => Some(candidate.clone()),
        _ => None,
    };
    let checkout_args: Vec<String> = if facts.local_input_exists {
        vec!["checkout".to_string(), ref_name.to_string()]
    } else if let Some(new_branch) = &new_tracking_branch {
        vec!["checkout".to_string(), new_branch.clone()]
    } else if facts.remote_exists {
        match (
            &facts.local_tracking_branch,
            &facts.tracked_branch_candidate,
        ) {
            (Some(tracking), _) => vec!["checkout".to_string(), tracking.clone()],
            (None, Some(candidate)) => vec![
                "checkout".to_string(),
                "--track".to_string(),
                "-b".to_string(),
                candidate.clone(),
                remote_ref.clone(),
            ],
            (None, None) => vec![
                "checkout".to_string(),
                "--track".to_string(),
                ref_name.to_string(),
            ],
        }
    } else {
        vec!["checkout".to_string(), ref_name.to_string()]
    };
    if checkout_args
        .last()
        .is_some_and(|argument| is_option_like_ref_name(argument))
    {
        return Err(OPTION_LIKE_REF_DETAIL);
    }
    let tracking_branch = new_tracking_branch.map(|new_branch| TrackingBranchSteps {
        create: vec![
            "branch".to_string(),
            "--no-track".to_string(),
            "--".to_string(),
            new_branch.clone(),
            remote_ref.clone(),
        ],
        set_upstream: vec![
            "branch".to_string(),
            format!("--set-upstream-to={remote_ref}"),
            "--".to_string(),
            new_branch.clone(),
        ],
        undo: vec![
            "update-ref".to_string(),
            "-d".to_string(),
            format!("refs/heads/{new_branch}"),
            remote_ref,
        ],
    });
    let mut checkout = checkout_args.clone();
    checkout.push("--".to_string());
    let writes_shared_config = checkout_args
        .get(1)
        .is_some_and(|argument| argument == "--track")
        || (!facts.local_input_exists && !facts.remote_exists);
    Ok(SwitchPlan {
        tracking_branch,
        checkout,
        writes_shared_config,
    })
}

/// `createRef`: `["branch", "--", <ref>]` plus the start point when given.
/// `Err(OPTION_LIKE_REF_DETAIL)` when `start_point` is option-like (Node checks only the start
/// point).
pub fn create_ref_args(
    ref_name: &str,
    start_point: Option<&str>,
) -> Result<Vec<String>, &'static str> {
    if start_point.is_some_and(is_option_like_ref_name) {
        return Err(OPTION_LIKE_REF_DETAIL);
    }
    let mut args = vec!["branch".to_string(), "--".to_string(), ref_name.to_string()];
    if let Some(start_point) = start_point {
        args.push(start_point.to_string());
    }
    Ok(args)
}

/// `initRepo`: `["init"]`.
pub fn init_args() -> Vec<String> {
    vec!["init".to_string()]
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn plans_a_switch_to_an_existing_local_branch() {
        let facts = SwitchFacts {
            local_input_exists: true,
            ..SwitchFacts::default()
        };
        let plan = switch_plan("feature", &facts).unwrap();
        assert_eq!(plan.checkout, strings(&["checkout", "feature", "--"]));
        assert_eq!(plan.tracking_branch, None);
        assert!(!plan.writes_shared_config);
    }

    #[test]
    fn plans_a_switch_to_the_local_tracking_branch() {
        let facts = SwitchFacts {
            remote_exists: true,
            local_tracking_branch: Some("feature".to_string()),
            ..SwitchFacts::default()
        };
        let plan = switch_plan("origin/feature", &facts).unwrap();
        assert_eq!(plan.checkout, strings(&["checkout", "feature", "--"]));
        assert_eq!(plan.tracking_branch, None);
        assert!(!plan.writes_shared_config);
    }

    #[test]
    fn plans_a_new_tracking_branch_before_checkout() {
        let facts = SwitchFacts {
            remote_exists: true,
            tracked_branch_candidate: Some("feature".to_string()),
            candidate_exists: false,
            ..SwitchFacts::default()
        };
        let plan = switch_plan("origin/feature", &facts).unwrap();
        assert_eq!(
            plan.tracking_branch,
            Some(TrackingBranchSteps {
                create: strings(&[
                    "branch",
                    "--no-track",
                    "--",
                    "feature",
                    "refs/remotes/origin/feature"
                ]),
                set_upstream: strings(&[
                    "branch",
                    "--set-upstream-to=refs/remotes/origin/feature",
                    "--",
                    "feature"
                ]),
                undo: strings(&[
                    "update-ref",
                    "-d",
                    "refs/heads/feature",
                    "refs/remotes/origin/feature"
                ]),
            })
        );
        assert_eq!(plan.checkout, strings(&["checkout", "feature", "--"]));
        assert!(!plan.writes_shared_config);
    }

    #[test]
    fn falls_back_to_track_when_the_candidate_exists() {
        let facts = SwitchFacts {
            remote_exists: true,
            tracked_branch_candidate: Some("feature".to_string()),
            candidate_exists: true,
            ..SwitchFacts::default()
        };
        let plan = switch_plan("origin/feature", &facts).unwrap();
        assert_eq!(plan.tracking_branch, None);
        assert_eq!(
            plan.checkout,
            strings(&[
                "checkout",
                "--track",
                "-b",
                "feature",
                "refs/remotes/origin/feature",
                "--"
            ])
        );
        assert!(plan.writes_shared_config);
    }

    #[test]
    fn tracks_a_remote_ref_without_a_candidate() {
        let facts = SwitchFacts {
            remote_exists: true,
            ..SwitchFacts::default()
        };
        let plan = switch_plan("foo", &facts).unwrap();
        assert_eq!(
            plan.checkout,
            strings(&["checkout", "--track", "foo", "--"])
        );
        assert!(plan.writes_shared_config);
    }

    #[test]
    fn switches_to_an_unknown_ref_and_lets_git_decide() {
        let plan = switch_plan("nope", &SwitchFacts::default()).unwrap();
        assert_eq!(plan.checkout, strings(&["checkout", "nope", "--"]));
        assert!(plan.writes_shared_config);
    }

    #[test]
    fn refuses_option_like_ref_names_but_allows_a_lone_dash() {
        let facts = SwitchFacts {
            local_input_exists: true,
            ..SwitchFacts::default()
        };
        assert_eq!(
            switch_plan("-x", &facts),
            Err("Ref names cannot start with '-'.")
        );
        let plan = switch_plan("-", &facts).unwrap();
        assert_eq!(plan.checkout, strings(&["checkout", "-", "--"]));
    }

    #[test]
    fn sorts_remote_names_by_length_stably() {
        assert_eq!(
            parse_remote_names("origin\nup\norigin/fork\n"),
            strings(&["origin/fork", "origin", "up"])
        );
        assert_eq!(parse_remote_names("bb\naa\n"), strings(&["bb", "aa"]));
    }

    #[test]
    fn picks_the_tracked_branch_candidate() {
        assert_eq!(
            tracked_branch_candidate("origin/fork/main", Some("origin\norigin/fork\n")),
            Some("main".to_string())
        );
        assert_eq!(
            tracked_branch_candidate("origin/feature", None),
            Some("feature".to_string())
        );
        assert_eq!(
            tracked_branch_candidate("upstream/", Some("upstream\n")),
            None
        );
        assert_eq!(tracked_branch_candidate("foo", Some("origin\n")), None);
    }

    #[test]
    fn parses_the_tracking_branch_by_upstream_ref() {
        let stdout =
            "main\trefs/remotes/origin/main\nfeature\trefs/remotes/origin/feature\n\nlocal\t\n";
        assert_eq!(
            parse_tracking_branch_by_upstream_ref(stdout, "refs/remotes/origin/feature"),
            Some("feature".to_string())
        );
        assert_eq!(
            parse_tracking_branch_by_upstream_ref(stdout, "refs/remotes/origin/other"),
            None
        );
    }

    #[test]
    fn decides_which_probes_are_needed() {
        assert!(needs_tracking_lookup(false, true));
        assert!(!needs_tracking_lookup(true, true));
        assert!(needs_remote_names(false, true, None));
        assert!(!needs_remote_names(false, true, Some("x")));
    }

    #[test]
    fn builds_create_ref_args() {
        assert_eq!(
            create_ref_args("feature", None),
            Ok(strings(&["branch", "--", "feature"]))
        );
        assert_eq!(
            create_ref_args("feature", Some("main")),
            Ok(strings(&["branch", "--", "feature", "main"]))
        );
        assert_eq!(
            create_ref_args("feature", Some("-f")),
            Err("Ref names cannot start with '-'.")
        );
        assert_eq!(
            create_ref_args("-f", None),
            Ok(strings(&["branch", "--", "-f"]))
        );
    }

    #[test]
    fn builds_init_current_branch_and_lookup_args() {
        assert_eq!(init_args(), strings(&["init"]));
        assert_eq!(
            current_branch_args(),
            strings(&["branch", "--show-current"])
        );
        assert_eq!(
            parse_current_branch("feature\n"),
            Some("feature".to_string())
        );
        assert_eq!(parse_current_branch("\n"), None);
        let lookup = tracking_lookup_args();
        assert_eq!(lookup[1], "--format=%(refname:lstrip=2)\t%(upstream)");
        assert!(lookup[1].contains('\t'));
    }
}
