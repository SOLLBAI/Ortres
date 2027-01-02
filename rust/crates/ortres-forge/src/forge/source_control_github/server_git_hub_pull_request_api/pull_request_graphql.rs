//! The documents of `pullRequest{Batches,Listings,Mutations,Reads,Reviews}.graphql.ts`, as the
//! generator splits them, and how `effect/graphql` joins them.

#[derive(Debug, Clone, Copy)]
pub struct Selection {
    pub alias: Option<&'static str>,
    pub name: &'static str,
    /// The odd entries are variable and fragment names, which a slice prefixes.
    pub body: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub struct Template {
    pub kind: &'static str,
    pub name: &'static str,
    pub variables: &'static [(&'static str, &'static str)],
    pub selections: &'static [Selection],
    pub fragments: &'static [(&'static str, &'static [&'static str])],
}

fn concat(left: &mut String, right: &str) {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '"' | '-');
    if left.chars().next_back().is_some_and(word) && right.chars().next().is_some_and(word) {
        left.push(' ');
    }
    left.push_str(right);
}

fn render_parts(parts: &[&str], prefix: &str) -> String {
    let mut text = String::new();
    for (index, part) in parts.iter().enumerate() {
        if index % 2 == 1 {
            text.push_str(prefix);
        }
        text.push_str(part);
    }
    text
}

impl Template {
    /// `render`: one operation that repeats this one once per prefix. The empty prefix renders it
    /// as written.
    pub fn render(&self, prefixes: &[String]) -> String {
        let mut text = self.kind.to_string();
        concat(&mut text, self.name);
        if !self.variables.is_empty() {
            let mut variables = String::new();
            for prefix in prefixes {
                for (name, body) in self.variables {
                    concat(&mut variables, &format!("${prefix}{name}:{body}"));
                }
            }
            concat(&mut text, &format!("({variables})"));
        }
        let mut selections = String::new();
        for prefix in prefixes {
            for selection in self.selections {
                let key = if prefix.is_empty() {
                    selection.alias.map(str::to_string)
                } else {
                    Some(format!(
                        "{prefix}{}",
                        selection.alias.unwrap_or(selection.name)
                    ))
                };
                let key = key.map(|key| format!("{key}:")).unwrap_or_default();
                let body = render_parts(selection.body, prefix);
                concat(&mut selections, &format!("{key}{}{body}", selection.name));
            }
        }
        concat(&mut text, &format!("{{{selections}}}"));
        for (name, body) in self.fragments {
            let shared = [String::new()];
            for prefix in if body.len() <= 1 { &shared } else { prefixes } {
                concat(&mut text, "fragment");
                concat(&mut text, &format!("{prefix}{name}"));
                concat(&mut text, &render_parts(body, prefix));
            }
        }
        text
    }

    /// `joinTemplate`.
    pub fn query(&self) -> String {
        self.render(&[String::new()])
    }
}

pub const PULL_REQUEST_SUMMARY: Template = Template {
    kind: "query",
    name: "PullRequestSummary",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("stacks", "Boolean!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){number title url state isDraft mergeable reviewDecision additions deletions changedFiles updatedAt mergedAt closedAt headRefName baseRefName author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}latestReviews(first:20){nodes{state isMinimized author{__typename login}}}commits(last:1){nodes{commit{statusCheckRollup{state}}}}stack@include(if:$",
            "stacks",
            "){number size baseRefName}stackEntry@include(if:$",
            "stacks",
            "){position}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_STATS: Template = Template {
    kind: "query",
    name: "PullRequestStats",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){additions deletions}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_STACK_MEMBERSHIP: Template = Template {
    kind: "query",
    name: "PullRequestStackMembership",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){stack{number size baseRefName}stackEntry{position}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_WATCH_FINGERPRINT: Template = Template {
    kind: "query",
    name: "PullRequestWatchFingerprint",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("mergeQueue", "Boolean!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){state mergeable headRefOid comments(first:100 orderBy:{field:UPDATED_AT direction:DESC}){totalCount nodes{lastEditedAt}}reviews(last:100){totalCount nodes{lastEditedAt}}reviewThreads{totalCount}mergeQueueRemovals:timelineItems(itemTypes:[REMOVED_FROM_MERGE_QUEUE_EVENT])@include(if:$",
            "mergeQueue",
            "){filteredCount}commits(last:1){nodes{commit{statusCheckRollup{contexts{checkRunCountsByState{state count}statusContextCountsByState{state count}}}}}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_SEARCH: Template = Template {
    kind: "query",
    name: "PullRequestSearch",
    variables: &[
        ("q", "String!"),
        ("first", "Int!"),
        ("after", "String"),
        ("stacks", "Boolean!"),
        ("stats", "Boolean!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "search",
        body: &[
            "(query:$",
            "q",
            " type:ISSUE first:$",
            "first",
            " after:$",
            "after",
            "){pageInfo{hasNextPage endCursor}nodes{__typename...",
            "PullRequestRow",
            "}}",
        ],
    }],
    fragments: &[(
        "PullRequestRow",
        &[
            "on PullRequest{stack@include(if:$",
            "stacks",
            "){number size baseRefName}stackEntry@include(if:$",
            "stacks",
            "){position}number title url author{__typename login avatarUrl...on User{name}}assignees(first:10){nodes{login avatarUrl name}}headRefName baseRefName state isDraft mergeable reviewDecision latestReviews(first:20){nodes{state isMinimized author{__typename login}}}additions@include(if:$",
            "stats",
            ")deletions@include(if:$",
            "stats",
            ")createdAt updatedAt mergedAt repository{nameWithOwner}reviewRequests(first:20){nodes{requestedReviewer{__typename...on User{login}...on Team{slug}}}}labels(first:20){nodes{name color description}}commits(last:1){nodes{commit{statusCheckRollup{state}}}}}",
        ],
    )],
};

pub const PULL_REQUEST_LIST: Template = Template {
    kind: "query",
    name: "PullRequestList",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("states", "[PullRequestState!]"),
        ("first", "Int!"),
        ("after", "String"),
        ("stacks", "Boolean!"),
        ("stats", "Boolean!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequests(first:$",
            "first",
            " after:$",
            "after",
            " states:$",
            "states",
            " orderBy:{field:CREATED_AT direction:DESC}){pageInfo{hasNextPage endCursor}nodes{...",
            "PullRequestRow",
            "}}}",
        ],
    }],
    fragments: &[(
        "PullRequestRow",
        &[
            "on PullRequest{stack@include(if:$",
            "stacks",
            "){number size baseRefName}stackEntry@include(if:$",
            "stacks",
            "){position}number title url author{__typename login avatarUrl...on User{name}}assignees(first:10){nodes{login avatarUrl name}}headRefName baseRefName state isDraft mergeable reviewDecision latestReviews(first:20){nodes{state isMinimized author{__typename login}}}additions@include(if:$",
            "stats",
            ")deletions@include(if:$",
            "stats",
            ")createdAt updatedAt mergedAt repository{nameWithOwner}reviewRequests(first:20){nodes{requestedReviewer{__typename...on User{login}...on Team{slug}}}}labels(first:20){nodes{name color description}}commits(last:1){nodes{commit{statusCheckRollup{state}}}}}",
        ],
    )],
};

pub const ADD_REVIEW_THREAD_REPLY: Template = Template {
    kind: "mutation",
    name: "AddReviewThreadReply",
    variables: &[("threadId", "ID!"), ("body", "String!")],
    selections: &[Selection {
        alias: None,
        name: "addPullRequestReviewThreadReply",
        body: &[
            "(input:{pullRequestReviewThreadId:$",
            "threadId",
            " body:$",
            "body",
            "}){comment{id}}",
        ],
    }],
    fragments: &[],
};

pub const ADD_REACTION: Template = Template {
    kind: "mutation",
    name: "AddReaction",
    variables: &[("subjectId", "ID!"), ("content", "ReactionContent!")],
    selections: &[Selection {
        alias: None,
        name: "addReaction",
        body: &[
            "(input:{subjectId:$",
            "subjectId",
            " content:$",
            "content",
            "}){reaction{content}}",
        ],
    }],
    fragments: &[],
};

pub const REMOVE_REACTION: Template = Template {
    kind: "mutation",
    name: "RemoveReaction",
    variables: &[("subjectId", "ID!"), ("content", "ReactionContent!")],
    selections: &[Selection {
        alias: None,
        name: "removeReaction",
        body: &[
            "(input:{subjectId:$",
            "subjectId",
            " content:$",
            "content",
            "}){reaction{content}}",
        ],
    }],
    fragments: &[],
};

pub const RESOLVE_REVIEW_THREAD: Template = Template {
    kind: "mutation",
    name: "ResolveReviewThread",
    variables: &[("threadId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "resolveReviewThread",
        body: &["(input:{threadId:$", "threadId", "}){thread{isResolved}}"],
    }],
    fragments: &[],
};

pub const UNRESOLVE_REVIEW_THREAD: Template = Template {
    kind: "mutation",
    name: "UnresolveReviewThread",
    variables: &[("threadId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "unresolveReviewThread",
        body: &["(input:{threadId:$", "threadId", "}){thread{isResolved}}"],
    }],
    fragments: &[],
};

pub const UPDATE_PULL_REQUEST: Template = Template {
    kind: "mutation",
    name: "UpdatePullRequest",
    variables: &[
        ("pullRequestId", "ID!"),
        ("title", "String"),
        ("body", "String"),
        ("maintainerCanModify", "Boolean"),
    ],
    selections: &[Selection {
        alias: None,
        name: "updatePullRequest",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            " title:$",
            "title",
            " body:$",
            "body",
            " maintainerCanModify:$",
            "maintainerCanModify",
            "}){pullRequest{id}}",
        ],
    }],
    fragments: &[],
};

pub const REVERT_PULL_REQUEST: Template = Template {
    kind: "mutation",
    name: "RevertPullRequest",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "revertPullRequest",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){revertPullRequest{id}}",
        ],
    }],
    fragments: &[],
};

pub const UPDATE_ISSUE_COMMENT: Template = Template {
    kind: "mutation",
    name: "UpdateIssueComment",
    variables: &[("commentId", "ID!"), ("body", "String!")],
    selections: &[Selection {
        alias: None,
        name: "updateIssueComment",
        body: &[
            "(input:{id:$",
            "commentId",
            " body:$",
            "body",
            "}){issueComment{id}}",
        ],
    }],
    fragments: &[],
};

pub const UPDATE_REVIEW_COMMENT: Template = Template {
    kind: "mutation",
    name: "UpdateReviewComment",
    variables: &[("commentId", "ID!"), ("body", "String!")],
    selections: &[Selection {
        alias: None,
        name: "updatePullRequestReviewComment",
        body: &[
            "(input:{pullRequestReviewCommentId:$",
            "commentId",
            " body:$",
            "body",
            "}){pullRequestReviewComment{id}}",
        ],
    }],
    fragments: &[],
};

pub const SET_FILE_VIEWED: Template = Template {
    kind: "mutation",
    name: "SetFileViewed",
    variables: &[
        ("pullRequestId", "ID!"),
        ("path", "String!"),
        ("viewed", "Boolean!"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "markFileAsViewed",
            body: &[
                "(input:{pullRequestId:$",
                "pullRequestId",
                " path:$",
                "path",
                "})@include(if:$",
                "viewed",
                "){clientMutationId}",
            ],
        },
        Selection {
            alias: None,
            name: "unmarkFileAsViewed",
            body: &[
                "(input:{pullRequestId:$",
                "pullRequestId",
                " path:$",
                "path",
                "})@skip(if:$",
                "viewed",
                "){clientMutationId}",
            ],
        },
    ],
    fragments: &[],
};

pub const MERGE_PULL_REQUEST: Template = Template {
    kind: "mutation",
    name: "MergePullRequest",
    variables: &[("input", "MergePullRequestInput!")],
    selections: &[Selection {
        alias: None,
        name: "mergePullRequest",
        body: &[
            "(input:$",
            "input",
            "){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const ENABLE_PULL_REQUEST_AUTO_MERGE: Template = Template {
    kind: "mutation",
    name: "EnablePullRequestAutoMerge",
    variables: &[("input", "EnablePullRequestAutoMergeInput!")],
    selections: &[Selection {
        alias: None,
        name: "enablePullRequestAutoMerge",
        body: &[
            "(input:$",
            "input",
            "){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const DISABLE_PULL_REQUEST_AUTO_MERGE: Template = Template {
    kind: "mutation",
    name: "DisablePullRequestAutoMerge",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "disablePullRequestAutoMerge",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const DISABLE_STACK_AUTO_MERGE: Template = Template {
    kind: "mutation",
    name: "DisableStackAutoMerge",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "disablePullRequestAutoMerge",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            " includeStack:true}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const UPDATE_PULL_REQUEST_BRANCH: Template = Template {
    kind: "mutation",
    name: "UpdatePullRequestBranch",
    variables: &[
        ("pullRequestId", "ID!"),
        ("expectedHeadOid", "GitObjectID!"),
        ("updateMethod", "PullRequestBranchUpdateMethod!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "updatePullRequestBranch",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            " expectedHeadOid:$",
            "expectedHeadOid",
            " updateMethod:$",
            "updateMethod",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const MARK_PULL_REQUEST_READY_FOR_REVIEW: Template = Template {
    kind: "mutation",
    name: "MarkPullRequestReadyForReview",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "markPullRequestReadyForReview",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const CONVERT_PULL_REQUEST_TO_DRAFT: Template = Template {
    kind: "mutation",
    name: "ConvertPullRequestToDraft",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "convertPullRequestToDraft",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const CLOSE_PULL_REQUEST: Template = Template {
    kind: "mutation",
    name: "ClosePullRequest",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "closePullRequest",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const REOPEN_PULL_REQUEST: Template = Template {
    kind: "mutation",
    name: "ReopenPullRequest",
    variables: &[("pullRequestId", "ID!")],
    selections: &[Selection {
        alias: None,
        name: "reopenPullRequest",
        body: &[
            "(input:{pullRequestId:$",
            "pullRequestId",
            "}){pullRequest{...PullRequestActionSummary}}",
        ],
    }],
    fragments: &[(
        "PullRequestActionSummary",
        &[
            "on PullRequest{number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid author{__typename login avatarUrl...on User{name}}autoMergeRequest{mergeMethod}isInMergeQueue mergeQueueEntry{state position}}",
        ],
    )],
};

pub const ADD_COMMENT: Template = Template {
    kind: "mutation",
    name: "AddComment",
    variables: &[("subjectId", "ID!"), ("body", "String!")],
    selections: &[Selection {
        alias: None,
        name: "addComment",
        body: &[
            "(input:{subjectId:$",
            "subjectId",
            " body:$",
            "body",
            "}){clientMutationId}",
        ],
    }],
    fragments: &[],
};

pub const DELETE_PULL_REQUEST_BRANCH: Template = Template {
    kind: "mutation",
    name: "DeletePullRequestBranch",
    variables: &[("input", "UpdateRefsInput!")],
    selections: &[Selection {
        alias: None,
        name: "updateRefs",
        body: &["(input:$", "input", "){clientMutationId}"],
    }],
    fragments: &[],
};

pub const ROUTING_IDENTITY_VIEWER: Template = Template {
    kind: "query",
    name: "RoutingIdentityViewer",
    variables: &[],
    selections: &[Selection {
        alias: None,
        name: "viewer",
        body: &["{databaseId login}"],
    }],
    fragments: &[],
};

pub const ACTOR_AVATARS: Template = Template {
    kind: "query",
    name: "ActorAvatars",
    variables: &[("ids", "[ID!]!")],
    selections: &[Selection {
        alias: None,
        name: "nodes",
        body: &[
            "(ids:$",
            "ids",
            "){__typename...on User{login avatarUrl}...on Bot{login avatarUrl}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_CORE: Template = Template {
    kind: "query",
    name: "PullRequestCore",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("headRef", "String!"),
        ("required", "Boolean!"),
        ("requestedReviewers", "Int!"),
        ("mergeQueue", "Boolean!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed autoMergeAllowed viewerPermission pullRequest(number:$",
            "number",
            "){number title url body state isDraft mergeable mergeStateStatus reviewDecision additions deletions changedFiles createdAt updatedAt mergedAt mergeCommit{oid}mergedBy{__typename login avatarUrl...on User{name}}closedAt headRefName baseRefName headRefOid isCrossRepository maintainerCanModify headRepositoryOwner{__typename login}headRepository{nameWithOwner viewerPermission}headRef{id}author{__typename login avatarUrl...on User{id name}}autoMergeRequest{mergeMethod}mergeQueueRemovals:timelineItems(last:1 itemTypes:[REMOVED_FROM_MERGE_QUEUE_EVENT])@include(if:$",
            "mergeQueue",
            "){nodes{__typename...on RemovedFromMergeQueueEvent{id createdAt reason}}}isInMergeQueue mergeQueueEntry{state position}viewerCanUpdate viewerDidAuthor viewerCanUpdateBranch baseRef{compare(headRef:$",
            "headRef",
            "){behindBy}}reviewRequests(first:$",
            "requestedReviewers",
            "){nodes{requestedReviewer{__typename...on User{login name}...on Bot{login}...on Team{slug combinedSlug teamName:name teamAvatarUrl:avatarUrl}}}}labels(first:100){nodes{name color description}}commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100){nodes{__typename...",
            "CheckContext",
            "}pageInfo{hasNextPage endCursor}}}}}}}}",
        ],
    }],
    fragments: &[(
        "CheckContext",
        &[
            "on StatusCheckRollupContext{__typename...on StatusContext{context state targetUrl createdAt description isRequired(pullRequestNumber:$",
            "number",
            ")@include(if:$",
            "required",
            ")}...on CheckRun{name status conclusion startedAt completedAt detailsUrl isRequired(pullRequestNumber:$",
            "number",
            ")@include(if:$",
            "required",
            ")checkSuite{workflowRun{event runNumber workflow{id name}}}}}",
        ],
    )],
};

pub const PULL_REQUEST_CHECK_CONTEXTS: Template = Template {
    kind: "query",
    name: "PullRequestCheckContexts",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("required", "Boolean!"),
        ("after", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){headRefOid commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100 after:$",
            "after",
            "){nodes{__typename...",
            "CheckContext",
            "}pageInfo{hasNextPage endCursor}}}}}}}}",
        ],
    }],
    fragments: &[(
        "CheckContext",
        &[
            "on StatusCheckRollupContext{__typename...on StatusContext{context state targetUrl createdAt description isRequired(pullRequestNumber:$",
            "number",
            ")@include(if:$",
            "required",
            ")}...on CheckRun{name status conclusion startedAt completedAt detailsUrl isRequired(pullRequestNumber:$",
            "number",
            ")@include(if:$",
            "required",
            ")checkSuite{workflowRun{event runNumber workflow{id name}}}}}",
        ],
    )],
};

pub const PULL_REQUEST_PREVIEW: Template = Template {
    kind: "query",
    name: "PullRequestPreview",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){number title url state isDraft createdAt author{__typename login avatarUrl...on User{name}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_ACTIVITY: Template = Template {
    kind: "query",
    name: "PullRequestActivity",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("head", "Boolean!"),
        ("withComments", "Boolean!"),
        ("commentsAfter", "String"),
        ("withReviews", "Boolean!"),
        ("reviewsAfter", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){author@include(if:$",
            "head",
            "){__typename login avatarUrl...on User{name}}commits(last:100)@include(if:$",
            "head",
            "){nodes{commit{id oid messageHeadline committedDate parents(first:1){totalCount}authors(first:10){nodes{name email user{login}}}}}}comments(first:100 after:$",
            "commentsAfter",
            ")@include(if:$",
            "withComments",
            "){pageInfo{hasNextPage endCursor}nodes{id body createdAt lastEditedAt url isMinimized author{__typename login avatarUrl...on User{name}}}}reviews(first:100 after:$",
            "reviewsAfter",
            ")@include(if:$",
            "withReviews",
            "){pageInfo{hasNextPage endCursor}nodes{id body state submittedAt lastEditedAt url isMinimized author{__typename login avatarUrl...on User{name}}}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_COMMIT_STATS: Template = Template {
    kind: "query",
    name: "PullRequestCommitStats",
    variables: &[("ids", "[ID!]!")],
    selections: &[Selection {
        alias: None,
        name: "nodes",
        body: &[
            "(ids:$",
            "ids",
            "){__typename...on Commit{oid additions deletions}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_HEADS: Template = Template {
    kind: "query",
    name: "PullRequestHeads",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("head", "String!"),
        ("after", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequests(first:100 after:$",
            "after",
            " states:[OPEN]headRefName:$",
            "head",
            "){pageInfo{hasNextPage endCursor}nodes{number headRefOid isCrossRepository headRepositoryOwner{__typename login}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_NODE_ID: Template = Template {
    kind: "query",
    name: "PullRequestNodeId",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){id}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_SUBJECT: Template = Template {
    kind: "query",
    name: "PullRequestSubject",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("subjectId", "ID!"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "repository",
            body: &[
                "(owner:$",
                "owner",
                " name:$",
                "name",
                "){pullRequest(number:$",
                "number",
                "){id}}",
            ],
        },
        Selection {
            alias: None,
            name: "node",
            body: &[
                "(id:$",
                "subjectId",
                "){__typename id...on IssueComment{pullRequest{id}}...on PullRequestReviewComment{reviewCommentPullRequest:pullRequest{id}}...on PullRequestReview{reviewPullRequest:pullRequest{id}}...on PullRequestReviewThread{threadPullRequest:pullRequest{id}}}",
            ],
        },
    ],
    fragments: &[],
};

pub const VIEWER_PERMISSIONS: Template = Template {
    kind: "query",
    name: "ViewerPermissions",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed autoMergeAllowed viewerPermission pullRequest(number:$",
            "number",
            "){viewerCanUpdate viewerDidAuthor headRepository{viewerPermission}}}",
        ],
    }],
    fragments: &[],
};

pub const REVIEWER_CANDIDATES: Template = Template {
    kind: "query",
    name: "ReviewerCandidates",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("query", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){assignableUsers(first:100 query:$",
            "query",
            "){pageInfo{hasNextPage}nodes{login name avatarUrl}}pullRequest(number:$",
            "number",
            "){author{__typename login}reviewRequests(first:100){nodes{requestedReviewer{__typename...on User{login name avatarUrl}...on Team{slug combinedSlug teamName:name teamAvatarUrl:avatarUrl}...on Bot{login avatarUrl}}}}}}",
        ],
    }],
    fragments: &[],
};

pub const LABEL_CANDIDATES: Template = Template {
    kind: "query",
    name: "LabelCandidates",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){labels(first:100 orderBy:{field:NAME direction:ASC}){pageInfo{hasNextPage}nodes{name color description}}pullRequest(number:$",
            "number",
            "){labels(first:100){nodes{name}}}}",
        ],
    }],
    fragments: &[],
};

pub const REPOSITORY_LABELS: Template = Template {
    kind: "query",
    name: "RepositoryLabels",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("query", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){labels(first:100 query:$",
            "query",
            " orderBy:{field:NAME direction:ASC}){pageInfo{hasNextPage}nodes{name color}}}",
        ],
    }],
    fragments: &[],
};

pub const REPOSITORY_REFERENCES: Template = Template {
    kind: "query",
    name: "RepositoryReferences",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("q", "String!"),
        ("number", "Int!"),
        ("exact", "Boolean!"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "search",
            body: &[
                "(query:$",
                "q",
                " type:ISSUE first:20){pageInfo{hasNextPage}nodes{__typename...ReferenceCandidate}}",
            ],
        },
        Selection {
            alias: None,
            name: "repository",
            body: &[
                "(owner:$",
                "owner",
                " name:$",
                "name",
                ")@include(if:$",
                "exact",
                "){issueOrPullRequest(number:$",
                "number",
                "){__typename...ReferenceCandidate}}",
            ],
        },
    ],
    fragments: &[(
        "ReferenceCandidate",
        &[
            "on IssueOrPullRequest{__typename...on Issue{number title issueState:state}...on PullRequest{number title pullRequestState:state}}",
        ],
    )],
};

pub const REPOSITORY_AUTHORS: Template = Template {
    kind: "query",
    name: "RepositoryAuthors",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("query", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){mentionableUsers(first:50 query:$",
            "query",
            "){pageInfo{hasNextPage}nodes{login name avatarUrl}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_FILES_VIEWED: Template = Template {
    kind: "query",
    name: "PullRequestFilesViewed",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("after", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){files(first:100 after:$",
            "after",
            "){pageInfo{hasNextPage endCursor}nodes{path viewerViewedState}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_FILE_STATS: Template = Template {
    kind: "query",
    name: "PullRequestFileStats",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("after", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){files(first:100 after:$",
            "after",
            "){pageInfo{hasNextPage endCursor}nodes{path additions deletions}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_MERGE_MESSAGE: Template = Template {
    kind: "query",
    name: "PullRequestMergeMessage",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("method", "PullRequestMergeMethod!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){isMergeQueueEnabled headRefOid viewerMergeBodyText(mergeType:$",
            "method",
            ")}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_ACTION_STATE: Template = Template {
    kind: "query",
    name: "PullRequestActionState",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("headRef", "String!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){id headRefOid isMergeQueueEnabled isInMergeQueue mergeStateStatus baseRef{compare(headRef:$",
            "headRef",
            "){behindBy}}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_BRANCH_TO_DELETE: Template = Template {
    kind: "query",
    name: "PullRequestBranchToDelete",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){state headRefName baseRefName headRefOid headRepository{id}}}",
        ],
    }],
    fragments: &[],
};

pub const PULL_REQUEST_SOURCE_BRANCH: Template = Template {
    kind: "query",
    name: "PullRequestSourceBranch",
    variables: &[("repositoryId", "ID!"), ("ref", "String!")],
    selections: &[Selection {
        alias: None,
        name: "node",
        body: &[
            "(id:$",
            "repositoryId",
            "){__typename...on Repository{defaultBranchRef{name}ref(qualifiedName:$",
            "ref",
            "){target{__typename oid}}}}",
        ],
    }],
    fragments: &[],
};

pub const REVIEW_THREADS: Template = Template {
    kind: "query",
    name: "ReviewThreads",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("requestedReviewers", "Int!"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "viewer",
            body: &["{login}"],
        },
        Selection {
            alias: None,
            name: "repository",
            body: &[
                "(owner:$",
                "owner",
                " name:$",
                "name",
                "){pullRequest(number:$",
                "number",
                "){reviewThreads(first:100){...ReviewThreadPage}viewerCanUpdate viewerDidAuthor author{__typename login avatarUrl}...Reactions comments(first:100){nodes{id lastEditedAt author{__typename login avatarUrl}...Reactions}}reviews(first:100){nodes{id lastEditedAt author{__typename login avatarUrl}...Reactions}}reviewRequests(first:$",
                "requestedReviewers",
                "){nodes{requestedReviewer{__typename...on User{login name avatarUrl}...on Bot{login avatarUrl}...on Team{combinedSlug teamName:name teamAvatarUrl:avatarUrl}}}}latestReviews(first:50){nodes{state isMinimized author{__typename login avatarUrl}}}reviewDismissals:timelineItems(itemTypes:[REVIEW_DISMISSED_EVENT]first:100){pageInfo{hasNextPage endCursor}nodes{__typename...on ReviewDismissedEvent{dismissalMessage review{id}}}}commits(last:100){nodes{commit{oid messageHeadline committedDate authors(first:3){nodes{name avatarUrl user{login}}}}}}}}",
            ],
        },
    ],
    fragments: &[
        (
            "ReviewThreadPage",
            &[
                "on PullRequestReviewThreadConnection{totalCount pageInfo{hasNextPage endCursor}nodes{id isResolved isOutdated path line diffSide comments(first:10){totalCount pageInfo{hasNextPage endCursor}nodes{...ThreadComment}}}}",
            ],
        ),
        (
            "Reactions",
            &[
                "on Reactable{__typename reactionGroups{content viewerHasReacted reactors(first:10){totalCount nodes{__typename...on User{login}...on Bot{login}...on Organization{login}...on Mannequin{login}}}}}",
            ],
        ),
        (
            "ThreadComment",
            &[
                "on PullRequestReviewComment{id author{__typename login avatarUrl}body createdAt lastEditedAt url isMinimized pullRequestReview{url}...Reactions}",
            ],
        ),
    ],
};

pub const REVIEW_THREAD_PAGES: Template = Template {
    kind: "query",
    name: "ReviewThreadPages",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("after", "String!"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "viewer",
            body: &["{login}"],
        },
        Selection {
            alias: None,
            name: "repository",
            body: &[
                "(owner:$",
                "owner",
                " name:$",
                "name",
                "){pullRequest(number:$",
                "number",
                "){reviewThreads(first:100 after:$",
                "after",
                "){...ReviewThreadPage}}}",
            ],
        },
    ],
    fragments: &[
        (
            "ReviewThreadPage",
            &[
                "on PullRequestReviewThreadConnection{totalCount pageInfo{hasNextPage endCursor}nodes{id isResolved isOutdated path line diffSide comments(first:10){totalCount pageInfo{hasNextPage endCursor}nodes{...ThreadComment}}}}",
            ],
        ),
        (
            "ThreadComment",
            &[
                "on PullRequestReviewComment{id author{__typename login avatarUrl}body createdAt lastEditedAt url isMinimized pullRequestReview{url}...Reactions}",
            ],
        ),
        (
            "Reactions",
            &[
                "on Reactable{__typename reactionGroups{content viewerHasReacted reactors(first:10){totalCount nodes{__typename...on User{login}...on Bot{login}...on Organization{login}...on Mannequin{login}}}}}",
            ],
        ),
    ],
};

pub const REVIEW_THREAD_COMMENTS: Template = Template {
    kind: "query",
    name: "ReviewThreadComments",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("threadId", "ID!"),
        ("after", "String"),
    ],
    selections: &[
        Selection {
            alias: None,
            name: "viewer",
            body: &["{login}"],
        },
        Selection {
            alias: None,
            name: "repository",
            body: &[
                "(owner:$",
                "owner",
                " name:$",
                "name",
                "){pullRequest(number:$",
                "number",
                "){id}}",
            ],
        },
        Selection {
            alias: None,
            name: "node",
            body: &[
                "(id:$",
                "threadId",
                "){__typename...on PullRequestReviewThread{pullRequest{id}comments(first:100 after:$",
                "after",
                "){pageInfo{hasNextPage endCursor}nodes{...ThreadComment}}}}",
            ],
        },
    ],
    fragments: &[
        (
            "ThreadComment",
            &[
                "on PullRequestReviewComment{id author{__typename login avatarUrl}body createdAt lastEditedAt url isMinimized pullRequestReview{url}...Reactions}",
            ],
        ),
        (
            "Reactions",
            &[
                "on Reactable{__typename reactionGroups{content viewerHasReacted reactors(first:10){totalCount nodes{__typename...on User{login}...on Bot{login}...on Organization{login}...on Mannequin{login}}}}}",
            ],
        ),
    ],
};

pub const REVIEW_DISMISSALS: Template = Template {
    kind: "query",
    name: "ReviewDismissals",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
        ("after", "String"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){timelineItems(itemTypes:[REVIEW_DISMISSED_EVENT]first:100 after:$",
            "after",
            "){pageInfo{hasNextPage endCursor}nodes{__typename...on ReviewDismissedEvent{dismissalMessage review{id}}}}}}",
        ],
    }],
    fragments: &[],
};
