// Writes `cases.json`: what is asked, and the world it is asked in. Everything here is made up.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const app = {
  attachmentId: "thread-app-00000000-0000-0000-0000-000000000000-html",
  server: "weather",
  tool: "get_weather",
  resourceUri: "ui://weather/dashboard",
};
const item = {
  id: "item-app",
  type: "dynamic_tool",
  toolName: "weather.get_weather",
  providerThreadId: "provider-thread",
  output: { t3McpApp: app },
};
const lineage = (parentThreadId, relationshipToParent) => ({
  parentThreadId,
  relationshipToParent,
});
const threads = {
  "thread-app": lineage(null, null),
  "thread-fork": lineage("thread-app", "fork"),
  "thread-fork-of-fork": lineage("thread-fork", "fork"),
  "thread-child": lineage("thread-app", "subagent"),
  "thread-other": lineage(null, null),
  "thread-cycle-a": lineage("thread-cycle-b", "fork"),
  "thread-cycle-b": lineage("thread-cycle-a", "fork"),
};
const tools = [
  {
    name: "refresh",
    description: "Does it.",
    inputSchema: { type: "object" },
    annotations: { readOnlyHint: true, title: "Refresh" },
  },
  { name: "save", inputSchema: { type: "object" } },
  {
    name: "model_only",
    inputSchema: { type: "object" },
    _meta: { ui: { visibility: ["model"] } },
  },
];
const apps = {
  tools,
  result: {
    content: [{ type: "text", text: "ok" }],
    structuredContent: { rows: 2 },
    isError: false,
  },
  contents: [{ uri: "ui://weather/app.html", mimeType: "text/html", text: "<p>Rain</p>" }],
};
const live = {
  item,
  threads,
  providerThreads: [{ id: "provider-thread", providerSessionId: "provider-session" }],
  session: { mcpApps: apps },
};
const cases = [];
const add = (name, method, payload, world) => cases.push({ name, method, payload, world });

const asked = { threadId: "thread-app", itemId: "item-app" };
const requests = {
  "mcpApps.callTool": { ...asked, name: "refresh", arguments: { city: "Oslo" } },
  "mcpApps.toolInfo": { ...asked, name: "refresh" },
  "mcpApps.readResource": { ...asked, uri: "ui://weather/app.html" },
};
const worlds = {
  answers: live,
  "no item": { ...live, item: null },
  "a call without an app": { ...live, item: { ...item, output: { text: "rain" } } },
  "an app of another tool": { ...live, item: { ...item, toolName: "weather.other" } },
  "an item without a provider thread": { ...live, item: { ...item, providerThreadId: null } },
  "an item that cannot be read": { ...live, itemFails: true },
  "a thread that cannot be read": { ...live, threads: {} },
  "no such provider thread": { ...live, providerThreads: [] },
  "a provider thread without a session": {
    ...live,
    providerThreads: [{ id: "provider-thread", providerSessionId: null }],
  },
  "a session that ended": { ...live, session: null },
  "sessions that cannot be looked up": { ...live, sessionFails: true },
  "a provider without apps": { ...live, session: {} },
  "an agent that stopped": { ...live, session: { mcpApps: { ...apps, fails: "stopped" } } },
  "an agent that fails": { ...live, session: { mcpApps: { ...apps, fails: "failed" } } },
};
for (const [method, payload] of Object.entries(requests)) {
  for (const [name, world] of Object.entries(worlds)) add(name, method, payload, world);
}
for (const method of ["mcpApps.callTool", "mcpApps.toolInfo"]) {
  for (const name of ["save", "model_only", "unknown"]) {
    add(`the tool ${name}`, method, { ...requests[method], name }, live);
  }
}

const context = { ...asked, conversationThreadId: "thread-app" };
const text = (value) => [{ type: "text", text: value }];
const offline = { ...live, session: null };
const update = (name, payload, world = offline) =>
  add(name, "mcpApps.updateModelContext", { ...context, ...payload }, world);
update("a text", { content: text("  indented value  ") });
update("texts and structured content", {
  content: [...text("one"), ...text("two")],
  structuredContent: { filter: "overdue", 10: "b", 9: "a" },
});
update("nothing", {});
update("blank text", { content: text("  ") });
update("an image", { content: [{ type: "image", data: "x" }] });
update("a text block without text", { content: [{ type: "text" }] });
update("more than 16 KiB", { content: text("表".repeat(6000)) });
for (const id of Object.keys(threads).slice(1)) {
  update(`the conversation ${id}`, { conversationThreadId: id, content: text("seen") });
}
update("a conversation that cannot be read", {
  conversationThreadId: "thread-gone",
  content: text("seen"),
});
update("a call without an app", { content: text("seen") }, worlds["a call without an app"]);

const signIn = { threadId: "thread-app", providerThreadId: "provider-thread", server: "linear" };
const page = "https://auth.example/approve?state=made-up";
const signIns = {
  "a page": { ...live, session: { mcpSignIn: { authorizationUrl: page } } },
  "signed in already": { ...live, session: { mcpSignIn: { authorizationUrl: null } } },
  "the agent's own error": {
    ...live,
    session: { mcpSignIn: { fails: "Approve the sign-in first." } },
  },
  "an agent that stopped": { ...live, session: { mcpSignIn: { fails: "stopped" } } },
  "an agent that fails": { ...live, session: { mcpSignIn: { fails: "failed" } } },
  "an agent without sign-in": { ...live, session: {} },
  "a session that ended": { ...live, session: null },
  "sessions that cannot be looked up": { ...live, sessionFails: true },
  "no such provider thread": { ...live, providerThreads: [] },
  "a thread that cannot be read": { ...live, threads: {} },
};
for (const [name, world] of Object.entries(signIns)) {
  add(name, "provider.mcpSignIn.start", signIn, world);
  const callbackUrl = "http://localhost/callback?code=made-up";
  add(name, "provider.mcpSignIn.complete", { ...signIn, callbackUrl }, world);
}

const accept = { instanceId: "agent", elicitationId: "elicitation-1" };
const waiting = { waiting: { instanceId: "agent", elicitationId: "elicitation-1" } };
const url = (name, payload, world) => add(name, "server.acceptAcpRegistryUrlAuth", payload, world);
url("the page that waits", accept, waiting);
url("no page", accept, {});
url("another page", { ...accept, elicitationId: "elicitation-2" }, waiting);
url("another agent", { ...accept, instanceId: "other" }, waiting);

const card = {
  id: "turn-item:secret-request:1",
  type: "secret_request",
  runId: "run-1",
  nodeId: "node-root",
  label: "GitHub token",
  reason: "Used as GH_TOKEN.",
  secretStatus: "pending",
};
const secrets = {
  card,
  projectId: "project-1",
  runs: [{ id: "run-1", status: "running" }],
  vault: { "fake://github/token": "made-up-from-vault" },
};
const withCard = (more, world) => ({ ...secrets, ...world, card: { ...card, ...more } });
const save = { type: "save", secret: "made-up" };
const reference = (provider, path) => ({
  type: "reference",
  reference: { provider, reference: path },
});
const answer = (name, given, world = secrets) =>
  add(
    name,
    "secrets.answerRequest",
    { threadId: "thread-app", turnItemId: card.id, answer: given },
    world,
  );
const fields = [
  { name: "email", label: "Email" },
  { name: "password", label: "Password" },
];
const values = { type: "save", values: { email: "ada", password: "made-up" } };
answer("saved", save);
answer("saved with all a card can hold", save, {
  ...withCard({
    url: "https://github.com/settings/tokens",
    placeholder: "ghp_…",
    delivery: "file",
  }),
});
answer("declined", { type: "decline" });
answer("a reference", reference("vault", "fake://github/token"));
answer("a reference that reads nothing", reference("vault", "fake://github/other"));
answer("a reference of an unknown provider", reference("other", "fake://github/token"));
answer("each field", values, withCard({ fields }));
answer("declined with fields", { type: "decline" }, withCard({ fields }));
answer("a field too few", { type: "save", values: { email: "ada" } }, withCard({ fields }));
answer(
  "a field of another name",
  { type: "save", values: { email: "a", pin: "1" } },
  withCard({ fields }),
);
answer("one secret for two fields", save, withCard({ fields }));
answer(
  "a reference for two fields",
  reference("vault", "fake://github/token"),
  withCard({ fields }),
);
answer("fields for one secret", values);
answer("no such card", save, { ...secrets, card: null });
answer("another kind of item", save, withCard({ type: "dynamic_tool" }));
answer("a card without a run", save, withCard({ runId: null }));
answer("a card without a node", save, withCard({ nodeId: null }));
answer("answered already", save, withCard({ secretStatus: "saved" }));
answer("no such run", save, { ...secrets, runs: [] });
for (const status of [
  "completed",
  "failed",
  "cancelled",
  "interrupted",
  "rolled_back",
  "waiting",
]) {
  answer(`a run that is ${status}`, save, { ...secrets, runs: [{ id: "run-1", status }] });
}
answer("a thread that cannot be read", save, { ...secrets, readFails: true });
answer("a store that is full", save, { ...secrets, storeFails: true });
answer("not recorded", save, { ...secrets, recordFails: true });
answer("a decline that is not recorded", { type: "decline" }, { ...secrets, recordFails: true });
answer("closed before it was recorded", save, { ...secrets, closedFirst: true });

NodeFS.writeFileSync(
  NodePath.join(import.meta.dirname, "cases.json"),
  `[\n${cases.map((one) => JSON.stringify(one)).join(",\n")}\n]\n`,
);
