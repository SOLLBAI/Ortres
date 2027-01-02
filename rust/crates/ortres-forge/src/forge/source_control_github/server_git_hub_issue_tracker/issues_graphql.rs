//! The documents of `issues.graphql.ts` and the two reactions of `pullRequestMutations.graphql.ts`
//! that `GitHubIssueTracker.ts` merges into its group, as the generator prints them.
#![allow(dead_code)]

pub struct Document {
    pub name: &'static str,
    pub query: &'static str,
}

pub const ISSUE_SEARCH: Document = Document {
    name: "IssueSearch",
    query: r#"query IssueSearch($q:String!$cursor:String$rows:Int!){search(query:$q type:ISSUE first:$rows after:$cursor){pageInfo{hasNextPage endCursor}nodes{__typename...on Issue{...IssueRow assignees(first:20){nodes{login name avatarUrl}}labels(first:20){nodes{name color}}comments{totalCount}}}}}fragment IssueRow on Issue{number title url state stateReason createdAt updatedAt closedAt author{__typename login avatarUrl...on User{name}}}"#,
};

pub const ISSUE_DETAIL: Document = Document {
    name: "IssueDetail",
    query: r#"query IssueDetail($owner:String!$name:String!$number:Int!){viewer{login}repository(owner:$owner name:$name){viewerPermission issue(number:$number){...IssueRow assignees(first:100){pageInfo{hasNextPage endCursor}nodes{login name avatarUrl}}labels(first:100){pageInfo{hasNextPage endCursor}nodes{name color}}body viewerCanUpdate viewerCanClose viewerCanReopen...Reactions comments(last:100){totalCount pageInfo{hasPreviousPage startCursor}nodes{id author{__typename login avatarUrl}body createdAt url isMinimized...Reactions}}closedByPullRequestsReferences(first:20 includeClosedPrs:true){pageInfo{hasNextPage endCursor}nodes{number title url state isDraft repository{nameWithOwner}}}timelineItems(last:100 itemTypes:[CLOSED_EVENT REOPENED_EVENT LABELED_EVENT UNLABELED_EVENT ASSIGNED_EVENT UNASSIGNED_EVENT RENAMED_TITLE_EVENT CROSS_REFERENCED_EVENT]){nodes{__typename...on ClosedEvent{id createdAt actor{__typename login avatarUrl}}...on ReopenedEvent{id createdAt actor{__typename login avatarUrl}}...on LabeledEvent{id createdAt actor{__typename login avatarUrl}label{name}}...on UnlabeledEvent{id createdAt actor{__typename login avatarUrl}label{name}}...on AssignedEvent{id createdAt actor{__typename login avatarUrl}assignee{__typename...on User{login name}...on Bot{login}}}...on UnassignedEvent{id createdAt actor{__typename login avatarUrl}assignee{__typename...on User{login name}...on Bot{login}}}...on RenamedTitleEvent{id createdAt actor{__typename login avatarUrl}currentTitle}...on CrossReferencedEvent{id createdAt actor{__typename login avatarUrl}source{__typename...on PullRequest{number title url state isDraft repository{nameWithOwner}}...on Issue{number url repository{nameWithOwner}}}}}}}}}fragment IssueRow on Issue{number title url state stateReason createdAt updatedAt closedAt author{__typename login avatarUrl...on User{name}}}fragment Reactions on Reactable{__typename reactionGroups{content viewerHasReacted reactors(first:10){totalCount nodes{__typename...on User{login}...on Bot{login}...on Organization{login}...on Mannequin{login}}}}}"#,
};

pub const ISSUE_COMMENTS: Document = Document {
    name: "IssueComments",
    query: r#"query IssueComments($owner:String!$name:String!$number:Int!$cursor:String!){viewer{login}repository(owner:$owner name:$name){issue(number:$number){comments(last:100 before:$cursor){pageInfo{hasPreviousPage startCursor}nodes{id author{__typename login avatarUrl}body createdAt url isMinimized...Reactions}}}}}fragment Reactions on Reactable{__typename reactionGroups{content viewerHasReacted reactors(first:10){totalCount nodes{__typename...on User{login}...on Bot{login}...on Organization{login}...on Mannequin{login}}}}}"#,
};

pub const ISSUE_LINK_METADATA: Document = Document {
    name: "IssueLinkMetadata",
    query: r#"query IssueLinkMetadata($owner:String!$name:String!$number:Int!){repository(owner:$owner name:$name){issue(number:$number){number title url}}}"#,
};

pub const ISSUE_NODE_ID: Document = Document {
    name: "IssueNodeId",
    query: r#"query IssueNodeId($owner:String!$name:String!$number:Int!){repository(owner:$owner name:$name){issue(number:$number){id state stateReason}}}"#,
};

pub const ISSUE_COMMENT_SCOPE: Document = Document {
    name: "IssueCommentScope",
    query: r#"query IssueCommentScope($owner:String!$name:String!$number:Int!$commentId:ID!){repository(owner:$owner name:$name){issue(number:$number){id}}node(id:$commentId){__typename...on IssueComment{issue{id}}}}"#,
};

pub const ISSUE_CANDIDATES: Document = Document {
    name: "IssueCandidates",
    query: r#"query IssueCandidates($owner:String!$name:String!){repository(owner:$owner name:$name){labels(first:100){pageInfo{hasNextPage}nodes{name color description}}assignableUsers(first:100){pageInfo{hasNextPage}nodes{login name avatarUrl}}}}"#,
};

pub const ISSUE_TEMPLATES: Document = Document {
    name: "IssueTemplates",
    query: r#"query IssueTemplates($owner:String!$name:String!){repository(owner:$owner name:$name){templateDirectory:object(expression:"HEAD:.github/ISSUE_TEMPLATE"){__typename...on Tree{entries{name object{__typename...on Blob{text isTruncated}}}}}issueTemplates{filename name about title body assignees(first:25){nodes{login}}labels(first:50){nodes{name}}}}}"#,
};

pub const ISSUE_VIEWER: Document = Document {
    name: "IssueViewer",
    query: r#"query IssueViewer{viewer{login}}"#,
};

pub const ISSUE_COLLECTIONS: Document = Document {
    name: "IssueCollections",
    query: r#"query IssueCollections($owner:String!$name:String!$number:Int!$labelsCursor:String$assigneesCursor:String$closingPullRequestsCursor:String$withLabels:Boolean!$withAssignees:Boolean!$withClosingPullRequests:Boolean!){repository(owner:$owner name:$name){issue(number:$number){labels(first:100 after:$labelsCursor)@include(if:$withLabels){pageInfo{hasNextPage endCursor}nodes{name color}}assignees(first:100 after:$assigneesCursor)@include(if:$withAssignees){pageInfo{hasNextPage endCursor}nodes{login name avatarUrl}}closedByPullRequestsReferences(first:100 after:$closingPullRequestsCursor includeClosedPrs:true)@include(if:$withClosingPullRequests){pageInfo{hasNextPage endCursor}nodes{number title url state isDraft repository{nameWithOwner}}}}}}"#,
};

pub const ISSUE_SEARCH_WITH_STATUS: Document = Document {
    name: "IssueSearchWithStatus",
    query: r#"query IssueSearchWithStatus($q:String!$cursor:String$rows:Int!){search(query:$q type:ISSUE first:$rows after:$cursor){pageInfo{hasNextPage endCursor}nodes{__typename...on Issue{...IssueRow status{...PlanningStatusFields}assignees(first:20){nodes{login name avatarUrl}}labels(first:20){nodes{name color}}comments{totalCount}}}}}fragment IssueRow on Issue{number title url state stateReason createdAt updatedAt closedAt author{__typename login avatarUrl...on User{name}}}fragment PlanningStatusFields on PlanningStatus{id name category{key state stateReason}}"#,
};

pub const ISSUE_STATUSES: Document = Document {
    name: "IssueStatuses",
    query: r#"query IssueStatuses($owner:String!$name:String!$number:Int!){repository(owner:$owner name:$name){planningStatuses(first:50){nodes{...PlanningStatusFields}}issue(number:$number){viewerCanSetStatus status{...PlanningStatusFields}}}}fragment PlanningStatusFields on PlanningStatus{id name category{key state stateReason}}"#,
};

pub const SET_ISSUE_STATUS: Document = Document {
    name: "SetIssueStatus",
    query: r#"mutation SetIssueStatus($issueId:ID!$statusId:ID!){setIssueStatus(input:{issueId:$issueId statusId:$statusId}){clientMutationId}}"#,
};

pub const ADD_REACTION: Document = Document {
    name: "AddReaction",
    query: r#"mutation AddReaction($subjectId:ID!$content:ReactionContent!){addReaction(input:{subjectId:$subjectId content:$content}){reaction{content}}}"#,
};

pub const REMOVE_REACTION: Document = Document {
    name: "RemoveReaction",
    query: r#"mutation RemoveReaction($subjectId:ID!$content:ReactionContent!){removeReaction(input:{subjectId:$subjectId content:$content}){reaction{content}}}"#,
};
