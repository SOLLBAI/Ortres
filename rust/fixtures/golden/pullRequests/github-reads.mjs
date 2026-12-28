// The GitHub the reads are recorded over: `acme/web`, which search covers, and `acme/api`, which it
// does not. In `acme/web` 7 is a busy open pull request, 8 a merged one whose author is gone, 10 a
// draft from a fork, 12 a small open one; 9 does not exist.
import { execute } from "./graphql.mjs";

const sha = (digit) => String(digit).repeat(40);
const page = (nodes, first = nodes.length, after) => {
  const start = after ? Number(after.slice(1)) : 0;
  const end = start + first;
  const hasNextPage = nodes.length > end;
  return {
    totalCount: nodes.length,
    pageInfo: {
      hasNextPage,
      endCursor: nodes.length === 0 ? null : `C${Math.min(end, nodes.length)}`,
    },
    nodes: nodes.slice(start, end),
  };
};
const connection = (nodes) => (args) => page(nodes, args.first ?? args.last, args.after);

const user = (login, name = null, fields = {}) => ({
  __typename: "User",
  id: `U_${login}`,
  login,
  name,
  avatarUrl: `https://avatars.example.test/${login}`,
  ...fields,
});
const octocat = user("octocat", "Octo Cat");
const ada = user("ada", "Ada");
const bot = {
  __typename: "Bot",
  id: "B_ci",
  login: "ci-helper",
  avatarUrl: "https://avatars.example.test/ci-helper",
};
const team = {
  __typename: "Team",
  slug: "platform",
  combinedSlug: "acme/platform",
  name: "Platform",
  avatarUrl: "https://avatars.example.test/platform",
};
const reaction = (content, people, viewerHasReacted = false) => ({
  content,
  viewerHasReacted,
  reactors: () => ({ totalCount: people.length, nodes: people }),
});
const label = (name, color, description = null) => ({ name, color, description });
const LABELS = [
  label("bug", "d73a4a", "Something is broken"),
  label("docs", "0075ca"),
  label("enhancement", "a2eeef", "New feature or request"),
];
const remark = (id, author, body, fields = {}) => ({
  __typename: fields.state ? "PullRequestReview" : "IssueComment",
  id,
  author,
  body,
  lastEditedAt: null,
  isMinimized: false,
  url: `https://github.com/acme/web/pull/7#${id}`,
  reactionGroups: [],
  ...fields,
});
const threadComment = (id, author, body, fields = {}) => ({
  ...remark(id, author, body, fields),
  __typename: "PullRequestReviewComment",
  createdAt: fields.createdAt ?? "2026-07-03T10:00:00Z",
  pullRequestReview: { url: "https://github.com/acme/web/pull/7#pullrequestreview-1" },
});
const commit = (digit, headline, fields = {}) => ({
  __typename: "Commit",
  id: `K${digit}`,
  oid: sha(digit),
  messageHeadline: headline,
  committedDate: `2026-07-0${digit}T08:00:00Z`,
  parents: () => ({ totalCount: 1 }),
  authors: connection([
    { name: "Ada", email: "ada@example.test", avatarUrl: ada.avatarUrl, user: { login: "ada" } },
  ]),
  additions: digit,
  deletions: 1,
  ...fields,
});
const checkRun = (name, status, conclusion, required) => ({
  __typename: "CheckRun",
  name,
  status,
  conclusion,
  startedAt: "2026-07-03T09:00:00Z",
  completedAt: status === "COMPLETED" ? "2026-07-03T09:05:00Z" : null,
  detailsUrl: `https://github.com/acme/web/actions/runs/1/job/${name.length}`,
  isRequired: required,
  checkSuite: {
    workflowRun: { event: "pull_request", runNumber: 4, workflow: { id: "W1", name: "CI" } },
  },
});

const headCommits = (state, contexts) => () => ({
  nodes: [
    {
      commit: {
        statusCheckRollup: state === null ? null : { state, contexts: connection(contexts) },
      },
    },
  ],
});

function pull(repository, number, fields) {
  const contexts = fields.contexts ?? [];
  const listed = fields.commitList ?? [commit(1, "First")];
  const timeline = fields.dismissals ?? [];
  const merged = fields.state === "MERGED";
  return {
    __typename: "PullRequest",
    id: `PR_${repository}_${number}`,
    number,
    title: `Change ${number}`,
    url: `https://github.com/${repository}/pull/${number}`,
    body: "",
    author: ada,
    state: "OPEN",
    isDraft: false,
    mergeable: "MERGEABLE",
    mergeStateStatus: "CLEAN",
    reviewDecision: null,
    additions: 3,
    deletions: 1,
    changedFiles: 1,
    createdAt: "2026-07-01T08:00:00Z",
    updatedAt: `2026-07-${String(number + 1).padStart(2, "0")}T08:00:00Z`,
    mergedAt: null,
    closedAt: null,
    mergeCommit: null,
    mergedBy: null,
    headRefName: `feature-${number}`,
    baseRefName: "main",
    headRefOid: sha(2),
    isCrossRepository: false,
    maintainerCanModify: false,
    headRepositoryOwner: { __typename: "Organization", login: "acme" },
    headRepository: { nameWithOwner: repository, viewerPermission: "WRITE" },
    headRef: { id: "REF" },
    autoMergeRequest: null,
    viewerCanUpdate: true,
    viewerDidAuthor: false,
    viewerCanUpdateBranch: false,
    baseRef: { compare: () => ({ behindBy: 0 }) },
    repository: { nameWithOwner: repository },
    stack: null,
    stackEntry: null,
    reactionGroups: [],
    ...fields,
    commits: ({ last }) =>
      last === 1
        ? headCommits(fields.rollup ?? null, contexts)()
        : { nodes: listed.map((commit) => ({ commit })) },
    timelineItems: ({ itemTypes }) =>
      page(itemTypes.includes("REVIEW_DISMISSED_EVENT") ? timeline : (fields.removals ?? []), 100),
    assignees: connection(fields.assignees ?? []),
    labels: connection(fields.labels ?? []),
    latestReviews: connection(fields.latestReviews ?? []),
    reviewRequests: connection(
      (fields.requested ?? []).map((requestedReviewer) => ({ requestedReviewer })),
    ),
    comments: connection(fields.comments ?? []),
    reviews: connection(fields.reviews ?? []),
    reviewThreads: connection(fields.threads ?? []),
    files: connection(fields.files ?? []),
    ...(merged ? { headRef: null } : {}),
  };
}

const LONG_THREAD = Array.from({ length: 12 }, (_, index) =>
  threadComment(`T1C${index + 1}`, index % 2 === 0 ? ada : octocat, `Remark ${index + 1}`, {
    createdAt: `2026-07-03T10:${String(index).padStart(2, "0")}:00Z`,
    ...(index === 10 ? { lastEditedAt: "2026-07-04T10:00:00Z", author: null } : {}),
    ...(index === 11 ? { isMinimized: true } : {}),
  }),
);
const thread = (id, comments, fields) => ({
  __typename: "PullRequestReviewThread",
  id,
  isResolved: false,
  isOutdated: false,
  path: "src/a.ts",
  line: 4,
  diffSide: "RIGHT",
  comments: connection(comments),
  pullRequest: { id: "PR_acme/web_7" },
  ...fields,
});
const THREADS = [
  thread("T1", LONG_THREAD),
  thread(
    "T2",
    [
      threadComment("T2C1", bot, "Old finding", {
        pullRequestReview: null,
        reactionGroups: [reaction("THUMBS_UP", [ada, octocat], true), reaction("EYES", [])],
      }),
    ],
    { isResolved: true, isOutdated: true, line: null, diffSide: "LEFT" },
  ),
];

const file = (path, additions, deletions) => ({ path, additions, deletions });
const REPOSITORIES = {
  "acme/web": [
    pull("acme/web", 7, {
      title: "Speed up the list",
      body: "Faster **lists**.",
      author: octocat,
      viewerDidAuthor: true,
      mergeStateStatus: "BLOCKED",
      additions: 12,
      deletions: 4,
      changedFiles: 4,
      reviewDecision: "CHANGES_REQUESTED",
      stack: { number: 3, size: 2, baseRefName: "main" },
      stackEntry: { position: 1 },
      baseRef: { compare: () => ({ behindBy: 2 }) },
      viewerCanUpdateBranch: true,
      autoMergeRequest: { mergeMethod: "SQUASH" },
      labels: [LABELS[0], LABELS[1]],
      assignees: [octocat],
      requested: [ada, team, bot],
      latestReviews: [
        { state: "CHANGES_REQUESTED", isMinimized: false, author: user("grace", "Grace") },
      ],
      rollup: "FAILURE",
      contexts: [
        checkRun("build", "COMPLETED", "SUCCESS", true),
        checkRun("test", "COMPLETED", "FAILURE", true),
        checkRun("lint", "IN_PROGRESS", null, false),
        {
          __typename: "StatusContext",
          context: "deploy/preview",
          state: "PENDING",
          targetUrl: "https://deploy.example.test/7",
          createdAt: "2026-07-03T09:00:00Z",
          description: "Waiting",
          isRequired: false,
        },
      ],
      commitList: [
        commit(1, "Start"),
        commit(2, "Merge main", { parents: () => ({ totalCount: 2 }) }),
        commit(3, "Finish", {
          authors: connection([
            {
              name: "Someone",
              email: "someone@example.test",
              avatarUrl: "https://avatars.example.test/0",
              user: null,
            },
          ]),
        }),
      ],
      comments: [
        remark("IC1", ada, "Looks promising", {
          createdAt: "2026-07-02T09:00:00Z",
          reactionGroups: [reaction("HEART", [octocat], true)],
        }),
        remark("IC2", bot, "Coverage went up", {
          createdAt: "2026-07-02T11:00:00Z",
          lastEditedAt: "2026-07-02T12:00:00Z",
        }),
        remark("IC3", null, "Spam", { createdAt: "2026-07-02T13:00:00Z", isMinimized: true }),
      ],
      reviews: [
        remark("R1", user("grace", "Grace"), "Please split this.", {
          state: "CHANGES_REQUESTED",
          submittedAt: "2026-07-03T10:00:00Z",
        }),
        remark("R2", null, "", { state: "DISMISSED", submittedAt: "2026-07-02T10:00:00Z" }),
        remark("R3", ada, "", { state: "COMMENTED", submittedAt: "2026-07-03T10:30:00Z" }),
      ],
      dismissals: [
        {
          __typename: "ReviewDismissedEvent",
          dismissalMessage: "No longer applies",
          review: { id: "R2" },
        },
      ],
      reactionGroups: [reaction("ROCKET", [ada])],
      threads: THREADS,
      files: [
        file("src/a.ts", 5, 1),
        file("src/a.test.ts", 4, 0),
        file("README.md", 1, 3),
        file("pnpm-lock.yaml", 2, 0),
      ],
    }),
    pull("acme/web", 8, {
      title: "Old change",
      author: null,
      state: "MERGED",
      mergeable: "UNKNOWN",
      mergedAt: "2026-07-09T08:00:00Z",
      closedAt: "2026-07-09T08:00:00Z",
      mergeCommit: { oid: sha(4) },
      mergedBy: ada,
      viewerCanUpdate: false,
      headRepository: null,
      headRepositoryOwner: null,
      baseRef: null,
      reviewDecision: "APPROVED",
      latestReviews: [{ state: "APPROVED", isMinimized: false, author: octocat }],
    }),
    pull("acme/web", 10, {
      title: "From a fork",
      isDraft: true,
      isCrossRepository: true,
      maintainerCanModify: true,
      headRepositoryOwner: { __typename: "User", login: "ada" },
      headRepository: { nameWithOwner: "ada/web", viewerPermission: "READ" },
      mergeable: "CONFLICTING",
      mergeStateStatus: "DIRTY",
      labels: [LABELS[2]],
      requested: [octocat],
      rollup: "PENDING",
      contexts: [checkRun("build", "QUEUED", null, true)],
    }),
    pull("acme/web", 12, { rollup: "SUCCESS" }),
  ],
  "acme/api": [
    pull("acme/api", 2, { title: "Unindexed", updatedAt: "2026-07-20T08:00:00Z" }),
    pull("acme/api", 3, { title: "Closed", state: "CLOSED", closedAt: "2026-07-05T08:00:00Z" }),
  ],
};

class GitHubError extends Error {
  constructor(type, message) {
    super(message);
    this.type = type;
  }
}

const pullRequest = (repository) => (args) => {
  const found = REPOSITORIES[repository].find((pull) => pull.number === args.number);
  if (found) return found;
  throw new GitHubError(
    "NOT_FOUND",
    `Could not resolve to a PullRequest with the number of ${args.number}.`,
  );
};
const matching = (items, query, keys) =>
  items.filter(
    (item) => !query || keys.some((key) => (item[key] ?? "").toLowerCase().includes(query)),
  );
const PEOPLE = [ada, octocat, user("grace", "Grace"), user("Zoe")];

function repositoryNamed({ owner, name }) {
  const repository = `${owner}/${name}`;
  if (!REPOSITORIES[repository])
    throw new GitHubError(
      "NOT_FOUND",
      `Could not resolve to a Repository with the name '${repository}'.`,
    );
  const one = pullRequest(repository);
  return {
    __typename: "Repository",
    mergeCommitAllowed: true,
    squashMergeAllowed: true,
    rebaseMergeAllowed: false,
    autoMergeAllowed: true,
    viewerPermission: "WRITE",
    pullRequest: one,
    issueOrPullRequest: one,
    pullRequests: ({ first, after, states }) =>
      page(
        REPOSITORIES[repository].filter((pull) => !states || states.includes(pull.state)),
        first,
        after,
      ),
    assignableUsers: ({ query }) => page(matching(PEOPLE, query, ["login", "name"])),
    mentionableUsers: ({ query }) => page(matching(PEOPLE, query, ["login", "name"])),
    labels: ({ query }) => page(matching(LABELS, query, ["name", "description"])),
  };
}

function search({ query, first, after }) {
  const words = query.match(/(?:[^\s"]|"[^"]*")+/g);
  const has = (word) => words.includes(word);
  const value = (name) => words.find((word) => word.startsWith(`${name}:`))?.slice(name.length + 1);
  const covered = has("repo:acme/web") ? REPOSITORIES["acme/web"] : [];
  const rows = covered.filter(
    (pull) =>
      (!has("is:open") || pull.state === "OPEN") &&
      (!has("is:merged") || pull.state === "MERGED") &&
      (!has("is:closed") || pull.state === "CLOSED") &&
      (!has("draft:true") || pull.isDraft) &&
      (!has("draft:false") || !pull.isDraft) &&
      (!has("status:failure") || pull.number === 7) &&
      (!value("label") ||
        value("label")
          .split(",")
          .some((name) =>
            pull.labels({}).nodes.some((label) => label.name === name.replaceAll('"', "")),
          )) &&
      (!value("author") || pull.author?.login === value("author")) &&
      (!value("updated") || pull.updatedAt <= value("updated").slice(2)) &&
      (!value("review-requested") || pull.number === 10) &&
      words
        .filter((word) => word.startsWith('"'))
        .every((word) => pull.title.toLowerCase().includes(word.slice(1, -1).toLowerCase())),
  );
  const issues = has("is:pr")
    ? []
    : [{ __typename: "Issue", number: 5, title: "The list is slow", state: "OPEN" }];
  return page(
    [...rows.toSorted((left, right) => (left.updatedAt < right.updatedAt ? 1 : -1)), ...issues],
    first,
    after,
  );
}

const ROOT = {
  viewer: { databaseId: 1, login: "octocat" },
  repository: repositoryNamed,
  search,
  node: ({ id }) => {
    const found = THREADS.find((thread) => thread.id === id);
    if (found) return found;
    throw new GitHubError(
      "NOT_FOUND",
      `Could not resolve to a node with the global id of '${id}'.`,
    );
  },
  nodes: ({ ids }) => {
    const known = [
      ada,
      octocat,
      bot,
      ...REPOSITORIES["acme/web"].flatMap((pull) => pull.nodes ?? []),
    ];
    const commits = [commit(1, "Start"), commit(2, "Merge main"), commit(3, "Finish")];
    return ids.map((id) => [...known, ...commits].find((node) => node.id === id) ?? null);
  },
};

export const graphQl = (query, variables) => execute(query, variables, ROOT);

export function rest(path) {
  if (path === "user") return { id: 1, login: "octocat" };
  if (path.startsWith("repos/acme/web/actions/runs?")) {
    if (!path.includes("status=action_required")) return { workflow_runs: [] };
    return {
      workflow_runs: [
        {
          id: 77,
          name: "Fork CI",
          html_url: "https://github.com/acme/web/actions/runs/77",
          status: "completed",
          conclusion: "action_required",
          event: "pull_request",
          head_branch: "feature-10",
          head_sha: sha(2),
          head_repository: { full_name: "ada/web", owner: { login: "ada" } },
        },
      ],
    };
  }
  return undefined;
}
