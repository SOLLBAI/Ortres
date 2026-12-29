// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Writes what the TypeScript MCP modules answer, for the Rust tests in
// rust/crates/ortresd/src/mcp. Run from apps/server:
//   node ../../rust/fixtures/golden/mcp_parts/export.mjs
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

const here = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
const server = NodePath.resolve(here, "../../../../apps/server");
const require = NodeModule.createRequire(NodePath.join(server, "package.json"));
const source = (path) => import(NodeURL.pathToFileURL(NodePath.join(server, "src", path)).href);
// Bare specifiers resolve from apps/server: this file has no node_modules above it.
const library = (specifier) => import(NodeURL.pathToFileURL(require.resolve(specifier)).href);
const [Effect, Layer, Schema, Context, Tool, Toolkit, McpServer, McpSchema, Stream, Response] =
  await Promise.all(
    [
      "effect/Effect",
      "effect/Layer",
      "effect/Schema",
      "effect/Context",
      "effect/ai/Tool",
      "effect/ai/Toolkit",
      "effect/ai/McpServer",
      "effect/ai/McpSchema",
      "effect/Stream",
      "effect/http/HttpServerResponse",
    ].map(library),
  );
const contracts = await import(
  NodeURL.pathToFileURL(
    NodeFS.realpathSync(NodePath.join(server, "node_modules/@ortres/contracts/src/index.ts")),
  ).href
);

const { advertisedJsonSchema } = await source("mcp/advertisedJsonSchema.ts");
const Instructions = await source("mcp/McpServerInstructions.ts");
const Access = await source("mcp/McpToolAccess.ts");
const Invocation = await source("mcp/McpInvocationContext.ts");
const McpHttpServer = await source("mcp/McpHttpServer.ts");
const threadAccess = await source("mcp/threadAccess.ts");
const PeerForwarding = await source("peer/PeerForwarding.ts");
const ThreadManagement = await source("orchestration-v2/ThreadManagementService.ts");
const { liveThreadShell } = await source("mcp/McpToolAccess.testkit.ts");

const write = (name, value) =>
  NodeFS.writeFileSync(NodePath.join(here, name), `${JSON.stringify(value)}\n`);

const catalog = JSON.parse(
  NodeFS.readFileSync(NodePath.resolve(here, "../../../schema/mcp-tools.json"), "utf8"),
);
const tools = new Map();
const toolkitsDir = NodePath.join(server, "src/mcp/toolkits");
for (const entry of NodeFS.readdirSync(toolkitsDir, { withFileTypes: true })) {
  if (!entry.isDirectory()) continue;
  const module = await source(`mcp/toolkits/${entry.name}/tools.ts`);
  for (const [name, toolkit] of Object.entries(module)) {
    if (!name.endsWith("Toolkit") || toolkit?.tools === undefined) continue;
    for (const tool of Object.values(toolkit.tools)) tools.set(tool.name, tool);
  }
}
const schemas = catalog.tools.map(({ name, inputSchema }) => {
  const tool = tools.get(name);
  if (tool === undefined) throw new Error(`no tool ${name}`);
  const advertised = advertisedJsonSchema(tool);
  if (JSON.stringify(advertised) !== JSON.stringify(inputSchema))
    throw new Error(`${name} differs from the catalog; run rust-mcp-tools first`);
  const linked =
    tool.parametersSchema?.fields?.environmentId === contracts.OrchestratorMcpEnvironmentTarget;
  return { name, linked, input: Tool.getJsonSchema(tool) };
});
// The inputs of advertisedJsonSchema.test.ts and shapes no tool has today.
const Every = Schema.Struct({ ms: Schema.Int });
const example = Tool.make("example", {
  parameters: Schema.Struct({
    threadId: Schema.optional(Schema.NullOr(Schema.String)),
    beforeRunId: Schema.NullOr(Schema.String),
    limit: Schema.optional(Schema.Int),
    every: Schema.Union([Every, Schema.fromJsonString(Every)]),
    target: Schema.optional(
      Schema.NullOr(
        Schema.Union([
          Schema.Struct({ kind: Schema.Literal("url"), url: Schema.String }),
          Schema.Struct({ kind: Schema.Literal("number"), number: Schema.Int }),
        ]),
      ),
    ),
    shared: Schema.Union([
      Schema.Struct({ a: Schema.Literal("x"), both: Schema.String, mixed: Schema.String }),
      Schema.Struct({ a: Schema.Literal("y"), both: Schema.String, mixed: Schema.Int }),
      Schema.Struct({ a: Schema.Literal("z"), both: Schema.String, mixed: Schema.Boolean }),
    ]),
    untagged: Schema.Union([
      Schema.Struct({ one: Schema.String }),
      Schema.Struct({ two: Schema.String }),
    ]),
  }),
});
schemas.push({ name: "example", linked: false, input: Tool.getJsonSchema(example) });
for (const item of schemas) {
  item.output =
    item.name === "example"
      ? advertisedJsonSchema(example)
      : advertisedJsonSchema(tools.get(item.name));
}
write("advertised_json_schema.json", schemas);

const capabilitySets = [
  [],
  ["server-instructions"],
  ["server-instructions", "preview"],
  ["server-instructions", "device"],
  ["server-instructions", "preview", "device"],
  ["preview", "device"],
];
const thread = (threadId, providerInstanceId = "codex") => ({ threadId, providerInstanceId });
const instructions = [];
for (const capabilities of capabilitySets) {
  for (const caller of [thread("thread:a"), undefined]) {
    instructions.push({
      capabilities,
      thread: caller !== undefined,
      output:
        Instructions.serverInstructionsFor({
          thread: caller,
          capabilities: new Set(capabilities),
        }) ?? null,
    });
  }
}
const sessions = [];
for (const method of ["POST", "GET", "DELETE"]) {
  for (const mcpMethod of [null, "initialize", "server/discover", "tools/list", ""]) {
    for (const sessionId of [null, "session", ""]) {
      const headers = {
        ...(mcpMethod === null ? {} : { "mcp-method": mcpMethod }),
        ...(sessionId === null ? {} : { "mcp-session-id": sessionId }),
      };
      sessions.push({
        method,
        mcpMethod,
        sessionId,
        output: Instructions.mayOpenSession({ method, headers }),
      });
    }
  }
}
const opening = { capabilities: {}, serverInfo: { name: "t3" } };
const messages = [
  { jsonrpc: "2.0", id: 1, result: opening },
  { jsonrpc: "2.0", id: 1, result: { capabilities: {}, supportedVersions: [] } },
  { jsonrpc: "2.0", id: 1, result: { ...opening, instructions: "mine" } },
  { jsonrpc: "2.0", id: 1, result: { ...opening, instructions: null, after: 1.5 } },
  { jsonrpc: "2.0", id: 1, result: { capabilities: [], serverInfo: {} } },
  { jsonrpc: "2.0", id: 1, result: { capabilities: {}, serverInfo: "t3" } },
  { jsonrpc: "2.0", id: 1, error: { code: 1 } },
  [{ jsonrpc: "2.0", id: 1, result: opening }],
  "text",
];
const bodies = [
  ...messages.map((message) => JSON.stringify(message)),
  "not json",
  "",
  `  ${JSON.stringify(messages[0])}  `,
  `\uFEFF${JSON.stringify(messages[0])}`,
];
const text = (response) => new TextDecoder().decode(response.body.body);
const whole = bodies.map((body) => {
  const response = Response.text(body, { contentType: "application/json" });
  const patched = Instructions.withServerInstructions(response, 'Use "T3".\nThen 🎉.');
  return { body, output: patched === response ? null : text(patched) };
});
const message = JSON.stringify(messages[0]);
const chunked = [
  [`event: message\ndata: ${message}\n\n`],
  [`data:${message}\r\n\r\n`],
  [`data:   ${message}\r`, `\ndata: {}\r\r\n: note\n`],
  [message.slice(0, 10), message.slice(10)],
  [`data: ${message.slice(0, 20)}`, message.slice(20)],
  ["data: é", "🎉\n", "", "tail"],
  [],
  ["\n"],
];
const streams = [];
for (const chunks of chunked) {
  // Split inside multi-byte characters too.
  const bytes = chunks.map((chunk) => [...new TextEncoder().encode(chunk)]);
  for (const size of [undefined, 1, 7]) {
    const all = bytes.flat();
    const parts =
      size === undefined
        ? bytes
        : Array.from({ length: Math.ceil(all.length / size) }, (_, index) =>
            all.slice(index * size, (index + 1) * size),
          );
    const response = Response.stream(
      Stream.fromIterable(parts.map((part) => Uint8Array.from(part))),
      { contentType: "text/event-stream" },
    );
    const patched = Instructions.withServerInstructions(response, "Use T3.");
    const out = await Effect.runPromise(Stream.runCollect(patched.body.stream));
    streams.push({
      chunks: parts,
      output: [...out].map((part) => new TextDecoder().decode(part)).join(""),
    });
  }
}
write("mcp_server_instructions.json", { instructions, sessions, whole, streams });

const link = (access) => ({
  sessionId: "session",
  label: "Laptop",
  ...(access === undefined ? {} : { access }),
});
const shell = (id, modes = {}, extra = {}) => ({ ...liveThreadShell(id, modes), ...extra });
const background = (id, providerInstanceId) =>
  shell(
    id,
    { activeRunId: null },
    {
      pendingBackgroundTasks: [
        {
          taskId: "task:background",
          kind: "subagent",
          ...(providerInstanceId === undefined ? {} : { providerInstanceId }),
        },
      ],
    },
  );
const archivedAt = liveThreadShell("thread:x").updatedAt;
const shells = [
  shell("thread:supervised", { runtimeMode: "approval-required" }),
  shell("thread:plan", { runtimeMode: "approval-required", interactionMode: "plan" }),
  shell("thread:full-access"),
  shell("thread:auto", { runtimeMode: "auto" }),
  shell("thread:edits", { runtimeMode: "auto-accept-edits" }),
  shell("thread:ended", { activeRunId: null }),
  background("thread:background", "codex"),
  background("thread:old-provider", "claude"),
  background("thread:unknown-owner", undefined),
  { ...background("thread:archived", "codex"), archivedAt },
  shell("thread:deleted", {}, { deletedAt: archivedAt }),
  shell("thread:fenced", {}, { linkOrigin: link("auto") }),
  shell("thread:fenced-unrecorded", {}, { linkOrigin: link(undefined) }),
  shell("thread:full-link", {}, { linkOrigin: link("full-access") }),
  shell(
    "thread:other-link",
    { runtimeMode: "auto" },
    { linkOrigin: { ...link("auto"), sessionId: "other" } },
  ),
  shell("mcp:5d0b4a3e-8c1f-4a52-9d37-2f6c7e1b9a04"),
  shell("thread:delegated-task:command%3Amcp%3Aa%20b"),
];
const byId = new Map(shells.map((item) => [item.id, item]));

const threadScope = (threadId, extra = {}) => ({
  environmentId: "environment",
  requestNamespace: `provider:${threadId}`,
  thread: { threadId, providerSessionId: "s", providerInstanceId: "codex" },
  client: undefined,
  capabilities: ["orchestration"],
  issuedAt: 0,
  ...extra,
});
const clientScope = (access, client = {}, extra = {}) => ({
  environmentId: "environment",
  requestNamespace: "client:session",
  thread: undefined,
  client: { sessionId: "session", label: "Claude Code", access, ...client },
  capabilities: ["orchestration"],
  issuedAt: 0,
  ...extra,
});
const scopes = {
  ...Object.fromEntries(shells.map((item) => [item.id, threadScope(item.id)])),
  missing: threadScope("thread:missing"),
  mismatched: {
    ...threadScope("thread:background"),
    thread: { threadId: "thread:background", providerSessionId: "s", providerInstanceId: "claude" },
  },
  previewOnly: threadScope("thread:full-access", { capabilities: ["preview"] }),
  linksOff: threadScope("thread:full-access", { linkedEnvironments: false }),
  linksOn: threadScope("thread:full-access", { linkedEnvironments: true }),
  ...Object.fromEntries(
    ["read-only", "approval-required", "auto-accept-edits", "auto", "full-access"].flatMap(
      (access) => [
        [`client ${access}`, clientScope(access)],
        [`linked ${access}`, clientScope(access, { linked: true })],
      ],
    ),
  ),
  atCeiling: clientScope(
    "full-access",
    { narrowedTo: { runtimeMode: "auto", interactionMode: "default" } },
    { runtimeModeCeiling: "auto" },
  ),
  planClient: clientScope("full-access", {
    narrowedTo: { runtimeMode: "full-access", interactionMode: "plan" },
  }),
  noCapability: clientScope("full-access", {}, { capabilities: [] }),
};
const asScope = (scope) => ({ ...scope, capabilities: new Set(scope.capabilities) });

const mcpClient = McpSchema.McpServerClient.of({
  clientId: 1,
  protocolVersion: "2025-06-18",
  clientCapabilities: {},
  clientInfo: { name: "golden", version: "1" },
  initializePayload: {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "golden", version: "1" },
  },
  getClient: Effect.die("unused"),
});

const probe = {
  success: Schema.Struct({ ran: Schema.String }),
  failure: contracts.OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [Invocation.McpInvocationContext, ThreadManagement.ThreadManagementService],
};
const parameters = {
  threadId: Schema.optional(Schema.String),
  runtimeMode: Schema.optional(Schema.String),
  interactionMode: Schema.optional(Schema.String),
};
const rules = (handler) => ({
  reads: Access.reads(handler),
  reads_as_caller: Access.readsAsCaller(handler),
  acts_as_caller: Access.actsAsCaller(handler),
  writes: Access.writes(handler),
  writes_linked_allowed: Access.writes(handler, { linkedCallers: "allowed" }),
  writes_with_capability: Access.writesWithCapability(handler),
  writes_threads: Access.writesThreads((input) => [input.threadId], handler),
  starts_threads: Access.startsThreads(
    (input) => input,
    (params, modes) =>
      handler(
        params,
        `${modes.runtimeMode}/${modes.interactionMode} ${JSON.stringify(modes.linkOrigin ?? null)}`,
      ),
    "stamped",
  ),
  starts_threads_unlinked: Access.startsThreads((input) => input, handler, {
    refused: "start a team",
  }),
  writes_environment: Access.writesEnvironment(handler),
  writes_environment_linked_allowed: Access.writesEnvironment(handler, {
    linkedCallers: "allowed",
  }),
  writes_owner_work: Access.writesOwnerWork("drive owner work", handler),
  either: Access.either(
    (input) => input.threadId === undefined,
    Access.actsAsCaller(handler),
    Access.writesThreads((input) => [input.threadId], handler),
  ),
});
const threadsLayer = Layer.mock(ThreadManagement.ThreadManagementService)({
  getThreadShell: (threadId) =>
    threadId === "thread:unreadable"
      ? Effect.fail("unreadable")
      : Effect.succeed(byId.get(threadId) ?? null),
  getProjectThreadRecords: () => Effect.succeed({}),
});
scopes.unreadable = threadScope("thread:unreadable");

const call = (layer, tool, scope, args) =>
  Effect.runPromise(
    McpServer.McpServer.pipe(
      Effect.flatMap((mcp) => mcp.callTool({ name: tool, arguments: args })),
      Effect.map(({ content }) =>
        JSON.parse(content.map((part) => (part.type === "text" ? part.text : "")).join("")),
      ),
      Effect.map((outcome) =>
        "code" in outcome ? { code: outcome.code, message: outcome.message } : outcome,
      ),
      Effect.provideService(Invocation.McpInvocationContext, asScope(scope)),
      Effect.provideService(McpSchema.McpServerClient, mcpClient),
      Effect.provide(layer),
    ),
  );
// Discovery hides these from a client outside a thread, so their refusal is asked of the handler.
const handle = (toolkit, handlers, tool, scope) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const built = yield* toolkit;
      const results = yield* Stream.runCollect(Stream.unwrap(built.handle(tool, {})));
      const { result } = [...results].at(-1);
      return "code" in result ? { code: result.code, message: result.message } : result;
    }).pipe(
      Effect.provide(Access.HandlersLayer.layer(Access.toLayer(toolkit, handlers))),
      Effect.provide(threadsLayer),
      Effect.provideService(Invocation.McpInvocationContext, asScope(scope)),
    ),
  );
const serverOf = (toolkit, handlers) =>
  McpHttpServer.toolkitRegistration(toolkit, Access.toLayer(toolkit, handlers)).pipe(
    Layer.provideMerge(McpHttpServer.layerInProcessMcpServer),
    Layer.provideMerge(threadsLayer),
  );
const threadOnly = new Set(["reads_as_caller", "acts_as_caller"]);
const toolkitOf = (names, extra) =>
  Toolkit.make(
    ...names.map((name) => {
      const tool = Tool.make(name, {
        ...probe,
        parameters: Schema.Struct({ ...parameters, ...extra }),
      });
      return threadOnly.has(name)
        ? tool.annotate(McpSchema.EnabledWhen, Invocation.hiddenFromOutsideClients)
        : tool;
    }),
  );
const names = Object.keys(rules(() => Effect.void));
const localHandlers = rules((_, ran) =>
  Effect.succeed({ ran: typeof ran === "string" ? ran : "ran" }),
);
const localToolkit = toolkitOf(names, {});
const local = serverOf(localToolkit, localHandlers);
const threadArgs = [undefined, "thread:missing", "thread:unreadable", ...byId.keys()].map((id) =>
  id === undefined ? {} : { threadId: id },
);
const modeArgs = [
  {},
  { runtimeMode: "inherit", interactionMode: "inherit" },
  { runtimeMode: "full-access" },
  { runtimeMode: "auto", interactionMode: "plan" },
  { interactionMode: "default" },
  { runtimeMode: "approval-required" },
];
const access = [];
for (const tool of names) {
  const argsList =
    tool === "writes_threads" || tool === "either"
      ? threadArgs
      : tool.startsWith("starts_threads")
        ? modeArgs
        : [{}];
  for (const [scope, value] of Object.entries(scopes)) {
    for (const args of argsList) {
      const output =
        threadOnly.has(tool) && value.thread === undefined
          ? await handle(localToolkit, localHandlers, tool, value)
          : await call(local, tool, value, args);
      access.push({ tool, scope, args, output });
    }
  }
}

// Every rule but the two that act as their caller may take a linked environment.
const linkedNames = names.filter((name) => !threadOnly.has(name));
const linkedServer = serverOf(
  toolkitOf(linkedNames, { environmentId: contracts.OrchestratorMcpEnvironmentTarget }),
  rules((params, ran) =>
    Effect.succeed({
      ran: "environmentId" in params ? "saw environmentId" : typeof ran === "string" ? ran : "ran",
    }),
  ),
).pipe(
  Layer.provide(
    Layer.mock(PeerForwarding.PeerForwarding)({
      call: (_scope, tool, environmentId) =>
        Effect.succeed({ ran: `${tool.name} in ${environmentId}` }),
    }),
  ),
);
const linked = [];
const linkedScopes = [
  "thread:supervised",
  "thread:plan",
  "thread:full-access",
  "thread:ended",
  "thread:fenced",
  "linksOff",
  "linksOn",
  "previewOnly",
  "client read-only",
  "client approval-required",
  "client full-access",
  "linked auto",
  "atCeiling",
];
for (const tool of linkedNames) {
  for (const scope of linkedScopes) {
    for (const environmentId of ["environment-box", "environment"]) {
      for (const extra of [
        {},
        { threadId: "thread:full-access" },
        { interactionMode: "default" },
      ]) {
        const args = { environmentId, ...extra };
        linked.push({
          tool,
          scope,
          args,
          output: await call(linkedServer, tool, scopes[scope], args),
        });
      }
    }
  }
}

const bare = "5d0b4a3e-8c1f-4a52-9d37-2f6c7e1b9a04";
const ids = [
  bare,
  `mcp:${bare}x`,
  "thread:delegated-task:command:mcp:a b",
  "thread:delegated-task:plain",
  "supervised",
  `t3-thread://v2/environment/thread:full-access`,
  `[Title](t3-thread://v2/environment/thread:full-access)`,
  `t3-thread://v1/thread:full-access`,
  `t3-thread://v2/elsewhere/thread:full-access`,
  `https://app.t3.codes/threads/environment/thread%3Afull-access`,
  `t3-thread://v2/environment/thread:deleted`,
  "thread:deleted",
  "thread:nope",
];
const notFound = [];
for (const scope of [
  "thread:full-access",
  "thread:fenced",
  "thread:full-link",
  "linksOff",
  "client full-access",
  "linked auto",
  "linked full-access",
  "previewOnly",
]) {
  for (const threadId of ids) {
    const output = await Effect.runPromise(
      threadAccess.readThread(threadId).pipe(
        Effect.map(() => ({ ran: "ran" })),
        Effect.catch((error) => Effect.succeed({ code: error.code, message: error.message })),
        Effect.provideService(Invocation.McpInvocationContext, asScope(scopes[scope])),
        Effect.provide(threadsLayer),
      ),
    );
    notFound.push({ scope, threadId, output });
  }
}

const encodeShell = Schema.encodeSync(contracts.OrchestrationV2ThreadShell);
write("mcp_tool_access.json", {
  shells: shells.map((item) => encodeShell(item)),
  scopes,
  access,
  linked,
  notFound,
});
void Context;
console.log({
  schemas: schemas.length,
  access: access.length,
  linked: linked.length,
  notFound: notFound.length,
});
console.log(
  schemas
    .filter((item) => item.linked)
    .map((item) => item.name)
    .join(" "),
);
