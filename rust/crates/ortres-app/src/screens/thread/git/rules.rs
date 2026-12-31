//! What a checkout offers next, worked out from its Git status (`GitActionsControl.logic.ts`).

use serde::Deserialize;

use super::strings;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Local {
    pub is_repo: bool,
    pub source_control_provider: Option<Provider>,
    pub has_primary_remote: bool,
    pub is_default_ref: bool,
    pub ref_name: Option<String>,
    pub has_working_tree_changes: bool,
    pub working_tree: WorkingTree,
    pub branch_changes: Option<BranchChanges>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Provider {
    pub kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkingTree {
    pub root_path: Option<String>,
    pub files: Vec<ChangedFile>,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ChangedFile {
    pub path: String,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BranchChanges {
    pub base_ref: Option<String>,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Remote {
    pub has_upstream: bool,
    pub ahead_count: u64,
    pub behind_count: u64,
    pub ahead_of_default_count: Option<u64>,
    pub pr: Option<PullRequest>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub is_draft: Option<bool>,
}

/// `mergeGitStatusParts`: the remote part comes later than the local one.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Status {
    pub local: Local,
    pub remote: Remote,
}

/// The lines changed on the branch, or in the folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub added: u64,
    pub removed: u64,
    /// What they are compared with; `None` for changes that are not committed.
    pub base: Option<String>,
}

/// `resolveChangesTotals` of a status: the branch's changes, or else those not committed.
pub fn changes(status: &Status) -> Totals {
    let tree = &status.local.working_tree;
    let uncommitted = Totals {
        added: tree.insertions,
        removed: tree.deletions,
        base: None,
    };
    let Some(branch) = &status.local.branch_changes else {
        return uncommitted;
    };
    if branch.insertions + branch.deletions == 0 && tree.insertions + tree.deletions > 0 {
        return uncommitted;
    }
    Totals {
        added: branch.insertions,
        removed: branch.deletions,
        base: branch.base_ref.clone(),
    }
}

/// What the host calls a pull request (`changeRequestTermKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Term {
    PullRequest,
    MergeRequest,
    ChangeRequest,
}

impl Term {
    /// The words of the host named `kind`.
    pub fn of(kind: &str) -> Self {
        if kind == "gitlab" {
            Self::MergeRequest
        } else if HOSTS.iter().any(|host| host.kind == kind) {
            Self::PullRequest
        } else {
            Self::ChangeRequest
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::PullRequest => "PR",
            Self::MergeRequest => "MR",
            Self::ChangeRequest => "change request",
        }
    }

    pub fn long(self) -> &'static str {
        match self {
            Self::PullRequest => "pull request",
            Self::MergeRequest => "merge request",
            Self::ChangeRequest => "change request",
        }
    }

    pub fn fill(self, text: &str) -> String {
        text.replace("{short}", self.short())
            .replace("{long}", self.long())
    }
}

/// The hosts this app knows, in the order of the web app's registry, with the words of the
/// publish dialog.
pub struct Host {
    pub kind: &'static str,
    pub label: &'static str,
    pub path_hint: &'static str,
    /// `None` where the signed-in account names the server.
    pub address: Option<&'static str>,
}

const fn host(
    kind: &'static str,
    label: &'static str,
    path_hint: &'static str,
    address: Option<&'static str>,
) -> Host {
    Host {
        kind,
        label,
        path_hint,
        address,
    }
}

pub const HOSTS: [Host; 8] = [
    host("github", "GitHub", "owner/repo", Some("github.com")),
    host(
        "cursor-origin",
        "Cursor Origin",
        "owner/repo",
        Some("origin.cursor.com"),
    ),
    host("gitlab", "GitLab", "group/project", Some("gitlab.com")),
    host("gitcafe", "GitCafe", "owner/repo", Some("git.cafe")),
    host(
        "tanstack-source",
        "TanStack Source",
        "owner/repo",
        Some("source.tanstack.com"),
    ),
    host("forgejo", "Forgejo / Gitea", "owner/repo", None),
    host(
        "bitbucket",
        "Bitbucket",
        "workspace/repository",
        Some("bitbucket.org"),
    ),
    host(
        "azure-devops",
        "Azure DevOps",
        "project/repository",
        Some("dev.azure.com"),
    ),
];

impl Status {
    pub fn term(&self) -> Term {
        let provider = self.local.source_control_provider.as_ref();
        provider.map_or(Term::PullRequest, |provider| Term::of(&provider.kind))
    }

    pub fn has_open_request(&self) -> bool {
        self.remote.pr.as_ref().is_some_and(|pr| pr.state == "open")
    }

    fn has_commits_to_propose(&self) -> bool {
        let ahead = self.remote.ahead_of_default_count;
        ahead.unwrap_or(self.remote.ahead_count) > 0
    }

    /// `resolveChangesTotals` without the server's own diff: the branch against its base, or
    /// what is not committed yet.
    pub fn changes(&self) -> (Option<&str>, u64, u64) {
        let tree = &self.local.working_tree;
        let tree = (None, tree.insertions, tree.deletions);
        let Some(branch) = &self.local.branch_changes else {
            return tree;
        };
        let branch = (
            branch.base_ref.as_deref(),
            branch.insertions,
            branch.deletions,
        );
        let changed = |(_, added, removed): (Option<&str>, u64, u64)| added > 0 || removed > 0;
        if changed(branch) || !changed(tree) {
            branch
        } else {
            tree
        }
    }
}

/// `GitStackedAction`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Commit,
    Push,
    CreateRequest,
    CommitPush,
    CommitPushRequest,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::CreateRequest => "create_pr",
            Self::CommitPush => "commit_push",
            Self::CommitPushRequest => "commit_push_pr",
        }
    }

    pub fn commits(self) -> bool {
        matches!(
            self,
            Self::Commit | Self::CommitPush | Self::CommitPushRequest
        )
    }

    /// `requiresDefaultBranchConfirmation`
    pub fn asks_on_default_branch(self) -> bool {
        self != Self::Commit
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    /// `Commit`, `Push` or `CreateRequest`.
    pub action: Action,
    pub label: String,
    /// Why it cannot be used now.
    pub disabled: Option<String>,
}

/// `buildMenuItems` with the reasons of `getMenuActionDisabledReason`.
pub fn menu_items(status: Option<&Status>, busy: bool) -> Vec<MenuItem> {
    let Some(status) = status else {
        return Vec::new();
    };
    let (local, remote, term) = (&status.local, &status.remote, status.term());
    let has_branch = local.ref_name.is_some();
    let behind = remote.behind_count > 0;
    let can_reach = remote.has_upstream || local.has_primary_remote;
    let reason = |checks: &[(bool, &str)]| {
        if busy {
            return Some(strings::BUSY.to_owned());
        }
        let blocked = checks.iter().find(|(blocked, _)| *blocked);
        blocked.map(|(_, text)| term.fill(text))
    };
    let mut items = vec![MenuItem {
        action: Action::Commit,
        label: strings::COMMIT.to_owned(),
        disabled: reason(&[(!local.has_working_tree_changes, strings::CLEAN)]),
    }];
    if !local.has_primary_remote {
        return items;
    }
    items.push(MenuItem {
        action: Action::Push,
        label: strings::PUSH.to_owned(),
        disabled: reason(&[
            (!has_branch, strings::PUSH_DETACHED),
            (behind, strings::PUSH_BEHIND),
            (!can_reach, strings::PUSH_NO_ORIGIN),
            (remote.ahead_count == 0, strings::NOTHING_TO_PUSH),
        ]),
    });
    if !status.has_open_request() {
        items.push(MenuItem {
            action: Action::CreateRequest,
            label: term.fill(strings::CREATE_REQUEST),
            disabled: reason(&[
                (!has_branch, strings::REQUEST_DETACHED),
                (!can_reach, strings::REQUEST_NO_ORIGIN),
                (!status.has_commits_to_propose(), strings::REQUEST_EMPTY),
                (behind, strings::REQUEST_BEHIND),
            ]),
        });
    }
    items
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Quick {
    Run(Action),
    Pull,
    Publish,
    /// Nothing to do, and why.
    Hint(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickAction {
    pub label: String,
    pub quick: Quick,
}

/// `resolveQuickAction`: the one step that makes most sense now.
pub fn quick_action(status: Option<&Status>, busy: bool) -> QuickAction {
    let hint = |label: &str, text: &str| QuickAction {
        label: label.to_owned(),
        quick: Quick::Hint(text.to_owned()),
    };
    if busy {
        return hint(strings::COMMIT, strings::BUSY);
    }
    let Some(status) = status else {
        return hint(strings::COMMIT, strings::NO_STATUS);
    };
    let (local, remote, term) = (&status.local, &status.remote, status.term());
    let run = |label: &str, action: Action| QuickAction {
        label: term.fill(label),
        quick: Quick::Run(action),
    };
    let open_request = status.has_open_request();
    let no_request = open_request || local.is_default_ref;
    let (ahead, behind) = (remote.ahead_count > 0, remote.behind_count > 0);
    let push = || {
        if no_request {
            run(strings::PUSH, Action::Push)
        } else {
            run(strings::PUSH_AND_CREATE, Action::CreateRequest)
        }
    };
    if local.ref_name.is_none() {
        return hint(strings::COMMIT, &term.fill(strings::NO_REF));
    }
    if local.has_working_tree_changes {
        return if behind || (!remote.has_upstream && !local.has_primary_remote) {
            run(strings::COMMIT, Action::Commit)
        } else if no_request {
            run(strings::COMMIT_PUSH, Action::CommitPush)
        } else {
            run(strings::COMMIT_PUSH_REQUEST, Action::CommitPushRequest)
        };
    }
    if !remote.has_upstream {
        return if !local.has_primary_remote {
            QuickAction {
                label: strings::PUBLISH.to_owned(),
                quick: Quick::Publish,
            }
        } else if ahead {
            push()
        } else if open_request {
            hint(strings::COMMIT, strings::UP_TO_DATE)
        } else {
            hint(strings::PUSH, strings::NOTHING_TO_PUSH)
        };
    }
    match (ahead, behind) {
        (true, true) => hint(strings::SYNC, strings::DIVERGED),
        (false, true) => QuickAction {
            label: strings::PULL.to_owned(),
            quick: Quick::Pull,
        },
        (true, false) => push(),
        (false, false) if !no_request && status.has_commits_to_propose() => {
            run(strings::CREATE_REQUEST, Action::CreateRequest)
        }
        (false, false) => hint(strings::COMMIT, strings::UP_TO_DATE),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultBranchCopy {
    pub title: String,
    pub description: String,
    pub go_on: String,
}

/// `resolveDefaultBranchActionDialogCopy`
pub fn default_branch_copy(
    action: Action,
    branch: &str,
    commits: bool,
    term: Term,
) -> DefaultBranchCopy {
    let only_push = matches!(action, Action::Push | Action::CommitPush);
    let (title, description, go_on) = match (only_push, commits) {
        (true, true) => (
            strings::DEFAULT_COMMIT_PUSH,
            strings::DEFAULT_COMMIT_PUSH_DETAIL,
            strings::COMMIT_PUSH_TO,
        ),
        (true, false) => (
            strings::DEFAULT_PUSH,
            strings::DEFAULT_PUSH_DETAIL,
            strings::PUSH_TO,
        ),
        (false, true) => (
            strings::DEFAULT_COMMIT_REQUEST,
            strings::DEFAULT_COMMIT_REQUEST_DETAIL,
            strings::COMMIT_PUSH_CREATE,
        ),
        (false, false) => (
            strings::DEFAULT_REQUEST,
            strings::DEFAULT_REQUEST_DETAIL,
            strings::PUSH_AND_CREATE,
        ),
    };
    let fill = |text: &str| term.fill(text).replace("{branch}", branch);
    DefaultBranchCopy {
        title: fill(title),
        description: fill(description),
        go_on: fill(go_on),
    }
}

/// `resolveFeatureBranchUnavailableReason`: the server names the branch after the new commit.
pub fn no_feature_branch(action: Action, branch: &str, has_changes: bool) -> Option<String> {
    let text = if !has_changes {
        strings::NO_BRANCH_NAME_CLEAN
    } else if !action.commits() {
        strings::NO_BRANCH_NAME_NO_COMMIT
    } else {
        return None;
    };
    Some(text.replace("{branch}", branch))
}

/// `formatGitActionElapsed`
pub fn elapsed(since_ms: i64, now_ms: i64) -> String {
    let seconds = (now_ms - since_ms).max(0) / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}
