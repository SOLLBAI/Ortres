// Records what Node's own services answer to `cases.json`, each in the world of its case, encoded
// by the schemas the server sends with. No server, agent or network takes part.
// Run from the repository root: node rust/fixtures/golden/thread-cards/record.mjs
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

const here = import.meta.dirname;
const server = NodePath.resolve(here, "../../../../apps/server");
// Packages resolve as they do for the server, so both share one copy of each.
const parentURL = NodeURL.pathToFileURL(NodePath.join(server, "package.json")).href;
NodeModule.registerHooks({
  resolve: (name, context, next) =>
    next(name, context.parentURL === import.meta.url ? { ...context, parentURL } : context),
});
const use = (name) => import(name);
const own = (path) => import(NodeURL.pathToFileURL(NodePath.join(server, "src", path)).href);

const Deferred = await use("effect/Deferred");
const Effect = await use("effect/Effect");
const Fiber = await use("effect/Fiber");
const Layer = await use("effect/Layer");
const Option = await use("effect/Option");
const Schema = await use("effect/Schema");
const Rpc = await use("effect/rpc/Rpc");
const TestClock = await use("effect/testing/TestClock");
const NodeServices = await use("@effect/platform-node/NodeServices");
const NodeCrypto = await use("@effect/platform-node/NodeCrypto");
const { ProviderMcpSignInError, SecretProviderKind, WsRpcGroup } = await use("@ortres/contracts");
const Coordinator = await use("@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator");
const Adapter = await use("@ortres/provider-core/server/ProviderAdapter");
const { defineSecretProviderDriver } = await use("@ortres/secret-provider-core/server/driver");
const SecretResolver = await use("@ortres/secret-provider-core/server/SecretResolver");
const { defineSecretProvider } = await use("@ortres/secret-provider-core/shared/definition");
const ServerSecretStore = await own("auth/ServerSecretStore.ts");
const McpAppModelContext = await own("mcpApps/McpAppModelContext.ts");
const McpAppRequests = await own("mcpApps/McpAppRequests.ts");
const McpSignIn = await own("mcpApps/McpSignIn.ts");
const Orchestrator = await own("orchestration-v2/Orchestrator.ts");
const Sessions = await own("orchestration-v2/ProviderSessionManager.ts");
const Management = await own("orchestration-v2/ThreadManagementService.ts");
const SecretRequests = await own("secrets/SecretRequests.ts");

const unread = (threadId) => new Orchestrator.OrchestratorProjectionError({ threadId });
const adapterError = (fails) =>
  fails === "stopped"
    ? new Adapter.ProviderAdapterSessionStoppedError({ driver: "claudeAgent" })
    : new Adapter.ProviderAdapterCapabilitiesError({ driver: "claudeAgent" });

const appsOf = ({ tools, result, contents, fails }) => {
  const give = (value) => (fails ? Effect.fail(adapterError(fails)) : Effect.succeed(value));
  return {
    listTools: () => give(tools),
    callTool: () => give(result),
    readResource: () => give({ contents }),
  };
};

const signInOf = ({ authorizationUrl, fails }) => {
  const give = (value, server) => {
    if (fails === undefined) return Effect.succeed(value);
    return fails === "stopped" || fails === "failed"
      ? Effect.fail(adapterError(fails))
      : Effect.fail(new ProviderMcpSignInError({ server, detail: fails }));
  };
  return {
    start: ({ server }) => give({ authorizationUrl }, server),
    complete: ({ server }) => give(undefined, server),
  };
};

const sessionOf = ({ mcpApps, mcpSignIn }) => ({
  ...(mcpApps && { mcpApps: appsOf(mcpApps) }),
  ...(mcpSignIn && { mcpSignIn: signInOf(mcpSignIn) }),
});

/** A thread with an MCP app, and the session of its agent. */
const appWorld = (world, seen) =>
  Layer.mergeAll(McpAppRequests.layer, McpSignIn.layer).pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(McpAppModelContext.McpAppModelContext)({
          set: (entry) => Effect.sync(() => void seen.push(entry)),
        }),
        Layer.mock(Orchestrator.OrchestratorV2)({
          getTurnItem: ({ threadId }) =>
            world.itemFails ? Effect.fail(unread(threadId)) : Effect.succeed(world.item),
        }),
        Layer.mock(Management.ThreadManagementService)({
          getThreadRecords: (id) =>
            world.threads[id] === undefined
              ? Effect.fail(unread(id))
              : Effect.succeed({
                  thread: { lineage: world.threads[id] },
                  providerThreads: world.providerThreads,
                }),
        }),
        Layer.mock(Sessions.ProviderSessionManagerV2)({
          get: (providerSessionId) =>
            world.sessionFails
              ? Effect.fail(new Sessions.ProviderSessionLookupError({ providerSessionId }))
              : Effect.succeed(
                  world.session === null ? Option.none() : Option.some(sessionOf(world.session)),
                ),
        }),
      ),
    ),
  );

const kind = SecretProviderKind.make("fake");
const vaultOf = (values) =>
  SecretResolver.layer({
    drivers: [
      defineSecretProviderDriver({
        kind,
        definition: defineSecretProvider({
          kind,
          label: "Fake",
          configSchema: Schema.Struct({}),
          isReference: (reference) => reference.startsWith("fake://"),
          referencePlaceholder: "fake://item",
          invalidReferenceMessage: "Use fake://item.",
        }),
        read: (_config, references) =>
          Effect.succeed(references.map((reference) => values[reference])),
      }),
    ],
    secretProviders: Effect.succeed({ vault: { kind, label: "Vault", config: {} } }),
  });

/** A thread with a secret request, and the store its answer goes to. */
const secretWorld = (world, seen, stored) => {
  let card = world.card;
  const store = {
    get: (name) => Effect.sync(() => Option.fromNullishOr(stored.get(name))),
    set: (name, value) => Effect.sync(() => void stored.set(name, value)),
    create: (name, value) =>
      world.storeFails
        ? Effect.fail(
            new ServerSecretStore.SecretStorePersistError({
              resource: "secret",
              cause: Object.assign(new Error("disk full"), { name: "PlatformError" }),
            }),
          )
        : Effect.sync(() => void stored.set(name, value)),
    getOrCreateRandom: (_name, bytes) => Effect.succeed(new Uint8Array(bytes).fill(7)),
    remove: (name) => Effect.sync(() => void stored.delete(name)),
  };
  return SecretRequests.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        vaultOf(world.vault),
        Layer.succeed(ServerSecretStore.ServerSecretStore, store),
        Layer.mock(Management.ThreadManagementService)({
          getThreadRecords: (id) =>
            world.readFails
              ? Effect.fail(unread(id))
              : Effect.sync(() => ({
                  thread: { projectId: world.projectId },
                  runs: world.runs,
                  turnItems: card === null ? [] : [card],
                })),
          dispatch: (command) =>
            world.recordFails
              ? Effect.fail(unread(command.threadId))
              : Effect.sync(() => {
                  seen.push(command);
                  const secretStatus = world.closedFirst ? "cancelled" : command.secretStatus;
                  card = { ...card, secretStatus };
                  return {};
                }),
        }),
      ),
    ),
    Layer.provide(Layer.merge(NodeServices.layer, NodeCrypto.layer)),
  );
};

const acceptPage = (world, payload) =>
  Effect.gen(function* () {
    const coordinator = yield* Coordinator.AcpRegistryRuntimeCoordinator;
    if (world.waiting === undefined) {
      return { accepted: yield* coordinator.acceptUrlAuthentication(payload) };
    }
    const { instanceId, elicitationId } = world.waiting;
    const shown = yield* Deferred.make();
    const watch = yield* Effect.forkChild(
      coordinator.watchUrlAuthAction(instanceId, (action) =>
        action === null ? Effect.void : Deferred.succeed(shown, action),
      ),
    );
    const action = { elicitationId, url: "https://auth.example/", message: "Sign in" };
    const asked = yield* Effect.forkChild(coordinator.requestUrlAuthentication(instanceId, action));
    yield* Deferred.await(shown);
    const accepted = yield* coordinator.acceptUrlAuthentication(payload);
    yield* Fiber.interruptAll([watch, asked]);
    return { accepted };
  }).pipe(Effect.provide(Coordinator.layer));

const apps = (member) => (payload) =>
  Effect.flatMap(McpAppRequests.McpAppRequests, (service) => service[member](payload));
const signIns = (member) => (payload) =>
  Effect.flatMap(McpSignIn.McpSignIn, (service) => service[member](payload));
const handlers = {
  "mcpApps.callTool": apps("callTool"),
  "mcpApps.toolInfo": apps("toolInfo"),
  "mcpApps.readResource": apps("readResource"),
  "mcpApps.updateModelContext": apps("updateModelContext"),
  "provider.mcpSignIn.start": signIns("start"),
  "provider.mcpSignIn.complete": signIns("complete"),
};

const secretsOf = (stored) =>
  [...stored.values()].map((bytes) => {
    const { savedAt: _savedAt, ...value } = JSON.parse(new TextDecoder().decode(bytes));
    return value;
  });

const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"));
const codecs = new Map(
  [...new Set(cases.map(({ method }) => method))].map((method) => {
    const rpc = WsRpcGroup.requests.get(method);
    const decode = Schema.decodeUnknownEffect(Schema.toCodecJson(rpc.payloadSchema));
    const encode = Schema.encodeUnknownEffect(Schema.toCodecJson(Rpc.exitSchema(rpc)));
    return [method, { decode, encode }];
  }),
);

const record = ({ name, method, payload, world }) =>
  Effect.gen(function* () {
    const { decode, encode } = codecs.get(method);
    const input = yield* decode(payload);
    const seen = [];
    const stored = new Map();
    let run;
    if (method === "server.acceptAcpRegistryUrlAuth") run = acceptPage(world, input);
    else if (method === "secrets.answerRequest") {
      run = Effect.flatMap(SecretRequests.SecretRequests, (service) => service.answer(input)).pipe(
        Effect.provide(secretWorld(world, seen, stored)),
      );
    } else run = handlers[method](input).pipe(Effect.provide(appWorld(world, seen)));
    const exit = yield* Effect.exit(run);
    const encoded = yield* encode(exit);
    // Whether anything stays stored, and what the thread is told.
    return JSON.stringify({ name, method, exit: encoded, seen, stored: secretsOf(stored) });
  }).pipe(Effect.provide(TestClock.layer()), Effect.scoped);

const lines = [];
for (const one of cases) lines.push(await Effect.runPromise(record(one)));
NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
