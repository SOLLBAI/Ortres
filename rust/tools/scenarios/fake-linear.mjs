// Stands in for Linear's GraphQL API, for the one team `ENG`. It keeps the issues it is given, so
// that a write can be read back, and notes down every mutation it is sent.
import * as NodeHttp from "node:http";

const AT = "2026-01-01T00:00:00.000Z";
const USER = {
  id: "user-1",
  name: "Scenario User",
  displayName: "scenario",
  email: "scenario@example.test",
  avatarUrl: null,
};
const STATES = [
  { id: "state-todo", name: "Todo", type: "unstarted", position: 1 },
  { id: "state-done", name: "Done", type: "completed", position: 2 },
  { id: "state-canceled", name: "Canceled", type: "canceled", position: 3 },
];
const LABEL = { id: "label-bug", name: "Bug", color: "#ff0000" };
const page = (nodes) => ({ nodes, pageInfo: { hasNextPage: false, endCursor: null } });

export async function startFakeLinear() {
  const issues = [];
  const mutations = [];
  const create = ({ title, description = "", labelIds = [], assigneeId = null }) => {
    const number = issues.length + 1;
    const issue = {
      id: `issue-${number}`,
      identifier: `ENG-${number}`,
      number,
      title,
      description,
      url: `https://linear.app/scenario/issue/ENG-${number}/scenario`,
      createdAt: AT,
      updatedAt: AT,
      completedAt: null,
      canceledAt: null,
      state: STATES[0],
      team: { key: "ENG" },
      creator: USER,
      botActor: null,
      assignee: assigneeId === null ? null : USER,
      labels: { nodes: labelIds.includes(LABEL.id) ? [LABEL] : [] },
      comments: [],
    };
    issues.push(issue);
    return issue;
  };
  create({ title: "Fix the login page", description: "It is blank.", labelIds: [LABEL.id] });
  create({ title: "Write the guide" });

  const find = (id) => issues.find((issue) => issue.identifier === id || issue.id === id);
  const answers = {
    T3Viewer: () => ({
      viewer: USER,
      organization: { urlKey: "scenario" },
      teams: { nodes: [{ id: "team-eng", key: "ENG", name: "Engineering" }] },
    }),
    T3Issues: ({ filter, first }) => {
      const closed = filter.state?.type?.in !== undefined;
      const words = filter.or?.[0]?.title?.containsIgnoreCase?.toLowerCase();
      const found = issues.filter(
        (issue) =>
          (filter.state === undefined || (issue.state.type !== "unstarted") === closed) &&
          (words === undefined || issue.title.toLowerCase().includes(words)),
      );
      return { issues: page(found.slice(0, first).map(({ comments: _, ...issue }) => issue)) };
    },
    T3Issue: ({ id }) => {
      const issue = find(id);
      if (issue === undefined) return undefined;
      return {
        issue: {
          ...issue,
          team: { key: "ENG", states: { nodes: STATES } },
          comments: page(issue.comments),
          reactions: [],
          attachments: { nodes: [] },
          history: { nodes: [] },
        },
      };
    },
    T3Team: ({ key }) => ({
      teams: {
        nodes:
          key === "ENG"
            ? [
                {
                  id: "team-eng",
                  key: "ENG",
                  name: "Engineering",
                  states: page(STATES),
                  labels: page([{ ...LABEL, description: null }]),
                  members: page([USER]),
                  templates: { nodes: [] },
                },
              ]
            : [],
      },
      issueLabels: page([]),
    }),
    T3IssueCreate: ({ input }) => {
      const { identifier, url } = create(input);
      return { issueCreate: { success: true, issue: { identifier, url } } };
    },
    T3IssueUpdate: ({ id, input }) => {
      const issue = find(id);
      const state = STATES.find((candidate) => candidate.id === input.stateId);
      if (issue === undefined || state === undefined) return undefined;
      Object.assign(issue, { state, completedAt: state.type === "completed" ? AT : null });
      return { issueUpdate: { success: true } };
    },
    T3CommentCreate: ({ input }) => {
      const issue = find(input.issueId);
      if (issue === undefined) return undefined;
      issue.comments.push({
        id: `comment-${issue.comments.length + 1}`,
        body: input.body,
        createdAt: AT,
        url: `${issue.url}#comment`,
        user: USER,
        botActor: null,
        reactions: [],
      });
      return { commentCreate: { success: true } };
    },
  };

  const server = NodeHttp.createServer((request, response) => {
    let text = "";
    request.on("data", (chunk) => (text += chunk));
    request.on("end", () => {
      const { operationName, variables = {} } = JSON.parse(text);
      if (/^T3(IssueCreate|IssueUpdate|CommentCreate)$/u.test(operationName)) {
        mutations.push({ operationName, variables });
      }
      const data = answers[operationName]?.(variables);
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify(
          data === undefined
            ? { data: null, errors: [{ message: "Entity not found: Issue" }] }
            : { data },
        ),
      );
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    url: `http://127.0.0.1:${server.address().port}/graphql`,
    mutations,
    close: () => {
      server.closeAllConnections();
      return new Promise((resolve) => server.close(resolve));
    },
  };
}
