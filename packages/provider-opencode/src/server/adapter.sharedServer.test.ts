import { NodeFileSystem, NodePath } from "@effect/platform-node";
import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import type { OpencodeClient } from "@opencode-ai/sdk/v2";
import { EnvironmentId, ProviderInstanceId, ProviderSessionId, ThreadId } from "@ortres/contracts";
import * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as TestClock from "effect/testing/TestClock";

import { OpenCodeSettings } from "../settings.ts";
import { makeOpenCodeAdapterV2, openCodePermissionRules } from "./adapter.ts";
import { t3McpServerName } from "./mcpServerName.ts";
import * as OpenCodeRuntime from "./OpenCodeRuntime.ts";

// No server URL: sessions borrow the pooled server.
const POOLED_SETTINGS = Schema.decodeSync(OpenCodeSettings)({});

const neverEndingEvents = (options?: { readonly signal?: AbortSignal }) => ({
  stream: {
    [Symbol.asyncIterator]: () => ({
      next: () =>
        new Promise<IteratorResult<never>>((resolve) => {
          const done = () => resolve({ done: true, value: undefined });
          if (options?.signal?.aborted) return done();
          options?.signal?.addEventListener("abort", done, { once: true });
        }),
    }),
  },
});

it.effect("runs every 1.x session on one pooled serve with a per-thread MCP server", () =>
  Effect.gen(function* () {
    let starts = 0;
    let stops = 0;
    const added: Array<{ directory: string; name: string; authorization: string }> = [];
    const disconnected: Array<{ directory: string; name: string }> = [];
    const created: Array<string> = [];
    const unused = (operation: string) => () => Effect.die(`${operation} is not used`);
    const runtime: OpenCodeRuntime.OpenCodeRuntime["Service"] = {
      startOpenCodeServerProcess: () =>
        Effect.gen(function* () {
          starts += 1;
          yield* Effect.addFinalizer(() =>
            Effect.sync(() => {
              stops += 1;
            }),
          );
          return {
            url: "http://127.0.0.1:4096",
            version: "1.14.19",
            isRunning: Effect.succeed(true),
            exitCode: Effect.never,
          };
        }),
      connectToOpenCodeServer: unused("connectToOpenCodeServer"),
      runOpenCodeCommand: unused("runOpenCodeCommand"),
      createOpenCodeSdkClient: ({ directory }) =>
        ({
          event: {
            subscribe: async (_input: unknown, options?: { readonly signal?: AbortSignal }) =>
              neverEndingEvents(options),
          },
          mcp: {
            add: async (input: {
              name: string;
              config: { headers: { Authorization: string } };
            }) => {
              added.push({
                directory,
                name: input.name,
                authorization: input.config.headers.Authorization,
              });
              return { data: {} };
            },
            disconnect: async (input: { name: string }) => {
              disconnected.push({ directory, name: input.name });
              return { data: true };
            },
          },
          session: {
            create: async () => {
              created.push(directory);
              return {
                data: { id: `ses_${created.length}`, time: { created: 1, updated: 1 } },
              };
            },
            update: async () => ({ data: {} }),
            abort: async () => ({ data: true }),
            children: async () => ({ data: [] }),
          },
        }) as unknown as OpencodeClient,
      loadOpenCodeInventory: unused("loadOpenCodeInventory"),
      loadOpenCodeSkills: unused("loadOpenCodeSkills"),
    };

    const instanceId = ProviderInstanceId.make("kilo");
    const adapter = yield* makeOpenCodeAdapterV2({
      instanceId,
      settings: POOLED_SETTINGS,
      environment: {},
    }).pipe(Effect.provideService(OpenCodeRuntime.OpenCodeRuntime, runtime));
    const mcpSessions = yield* McpProviderSessions.McpProviderSessions;

    const members = ["alpha", "beta", "gamma"].map((name) => ({
      threadId: ThreadId.make(`thread-team-${name}`),
      cwd: `/worktrees/${name}`,
      authorization: `Bearer token-${name}`,
    }));
    const sessions: Array<{
      readonly scope: Scope.Closeable;
      readonly runtime: ProviderAdapter.ProviderAdapterV2SessionRuntime;
    }> = [];
    for (const member of members) {
      yield* mcpSessions.set({
        environmentId: EnvironmentId.make("environment-test"),
        threadId: member.threadId,
        providerSessionId: `session-${member.threadId}`,
        providerInstanceId: instanceId,
        endpoint: "http://127.0.0.1:3773/mcp",
        authorizationHeader: member.authorization,
        browserToolsAvailable: false,
      });
      const scope = yield* Scope.make();
      const policy = ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
        runtimeMode: "full-access",
        interactionMode: "default",
        cwd: member.cwd,
      });
      const modelSelection = { instanceId, model: "anthropic/claude-sonnet", options: [] };
      const session = yield* adapter
        .openSession({
          threadId: member.threadId,
          providerSessionId: ProviderSessionId.make(`session-${member.threadId}`),
          modelSelection,
          runtimePolicy: policy,
        })
        .pipe(Effect.provideService(Scope.Scope, scope));
      yield* session.ensureThread({
        threadId: member.threadId,
        modelSelection,
        runtimePolicy: policy,
      });
      sessions.push({ scope, runtime: session });
    }

    assert.strictEqual(starts, 1, "three sessions share one serve process");
    assert.deepStrictEqual(created, ["/worktrees/alpha", "/worktrees/beta", "/worktrees/gamma"]);
    const expectedMcp = yield* Effect.forEach(members, (member) =>
      t3McpServerName(member.threadId).pipe(
        Effect.map((name) => ({
          directory: member.cwd,
          name,
          authorization: member.authorization,
        })),
      ),
    ).pipe(Effect.provide(Digest.layerWebCrypto));
    assert.deepStrictEqual(added, expectedMcp);
    const keys = new Set(sessions.map(({ runtime }) => runtime.sharedProcessKey));
    assert.strictEqual(keys.size, 1);
    assert.isString([...keys][0]);

    // The pooled server stays while any session borrows it.
    yield* Scope.close(sessions[0]!.scope, Exit.void);
    yield* Scope.close(sessions[1]!.scope, Exit.void);
    yield* TestClock.adjust("1 minute");
    assert.strictEqual(stops, 0);

    yield* Scope.close(sessions[2]!.scope, Exit.void);
    assert.deepStrictEqual(
      disconnected,
      expectedMcp.map(({ directory, name }) => ({ directory, name })),
    );
    // Releasing the last borrow lets the idle server close.
    yield* TestClock.adjust("1 minute");
    assert.strictEqual(stops, 1);
    assert.strictEqual(starts, 1);
  }).pipe(
    Effect.scoped,
    Effect.provide(
      Layer.mergeAll(
        IdAllocator.layer,
        McpProviderSessions.layer,
        TestProviderHost.layer().pipe(Layer.provide(NodeServices.layer)),
      ),
    ),
  ),
);

it.effect("closing one session does not disconnect a library server another session uses", () =>
  Effect.gen(function* () {
    const host = yield* ProviderHost.ProviderHost;
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const libraryDir = path.join(host.paths.baseDir, "library");
    yield* fileSystem.makeDirectory(libraryDir, { recursive: true });
    yield* fileSystem.writeFileString(
      path.join(libraryDir, "mcp.json"),
      JSON.stringify({
        mcpServers: {
          github: { command: "github-mcp-server", args: ["stdio"] },
        },
      }),
    );

    const disconnected: Array<{ directory: string; name: string }> = [];
    const runtime: OpenCodeRuntime.OpenCodeRuntime["Service"] = {
      startOpenCodeServerProcess: () =>
        Effect.succeed({
          url: "http://127.0.0.1:4096",
          version: "1.14.19",
          isRunning: Effect.succeed(true),
          exitCode: Effect.never,
        }),
      connectToOpenCodeServer: () => Effect.die("connectToOpenCodeServer is not used"),
      runOpenCodeCommand: () => Effect.die("runOpenCodeCommand is not used"),
      createOpenCodeSdkClient: ({ directory }) =>
        ({
          event: {
            subscribe: async (_input: unknown, options?: { readonly signal?: AbortSignal }) =>
              neverEndingEvents(options),
          },
          mcp: {
            add: async () => ({ data: {} }),
            disconnect: async (input: { name: string }) => {
              disconnected.push({ directory, name: input.name });
              return { data: true };
            },
          },
          session: {
            create: async () => ({
              data: { id: `ses_${directory}`, time: { created: 1, updated: 1 } },
            }),
            update: async () => ({ data: {} }),
            abort: async () => ({ data: true }),
            children: async () => ({ data: [] }),
          },
        }) as unknown as OpencodeClient,
      loadOpenCodeInventory: () => Effect.die("loadOpenCodeInventory is not used"),
      loadOpenCodeSkills: () => Effect.die("loadOpenCodeSkills is not used"),
    };

    const instanceId = ProviderInstanceId.make("kilo");
    const adapter = yield* makeOpenCodeAdapterV2({
      instanceId,
      settings: POOLED_SETTINGS,
      environment: {},
    }).pipe(Effect.provideService(OpenCodeRuntime.OpenCodeRuntime, runtime));

    const folder = "/worktrees/shared-folder";
    const open = (name: string) =>
      Effect.gen(function* () {
        const threadId = ThreadId.make(`thread-${name}`);
        const scope = yield* Scope.make();
        const policy = ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
          runtimeMode: "full-access",
          interactionMode: "default",
          cwd: folder,
        });
        const modelSelection = { instanceId, model: "anthropic/claude-sonnet", options: [] };
        const session = yield* adapter
          .openSession({
            threadId,
            providerSessionId: ProviderSessionId.make(`session-${name}`),
            modelSelection,
            runtimePolicy: policy,
          })
          .pipe(Effect.provideService(Scope.Scope, scope));
        yield* session.ensureThread({ threadId, modelSelection, runtimePolicy: policy });
        return scope;
      });

    const first = yield* open("alpha");
    const second = yield* open("beta");

    yield* Scope.close(first, Exit.void);
    assert.deepStrictEqual(
      disconnected.filter((entry) => entry.name === "github"),
      [],
      "the library server stays connected while the second session uses it",
    );

    yield* Scope.close(second, Exit.void);
    assert.deepStrictEqual(
      disconnected.filter((entry) => entry.name === "github"),
      [{ directory: folder, name: "github" }],
    );
  }).pipe(
    Effect.scoped,
    Effect.provide(
      Layer.mergeAll(
        IdAllocator.layer,
        McpProviderSessions.layer,
        TestProviderHost.layer().pipe(Layer.provide(NodeServices.layer)),
        NodeFileSystem.layer,
        NodePath.layer,
      ),
    ),
  ),
);

it("hides other threads' T3 MCP servers and keeps the policy's action for this thread's", () => {
  const actionFor = (rules: ReturnType<typeof openCodePermissionRules>, tool: string) =>
    rules.findLast((rule) => new RegExp(`^${rule.permission.replaceAll("*", ".*")}$`).test(tool))
      ?.action;
  const policy = (runtimeMode: ProviderAdapter.ProviderAdapterV2RuntimePolicy["runtimeMode"]) =>
    ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
      runtimeMode,
      interactionMode: "default",
      cwd: null,
    });
  const own = "t3-code-thread-team-alpha";
  const fullAccess = openCodePermissionRules(policy("full-access"), own);
  assert.strictEqual(actionFor(fullAccess, `${own}_send_to_user`), "allow");
  assert.strictEqual(actionFor(fullAccess, "t3-code-thread-team-beta_send_to_user"), "deny");
  const approval = openCodePermissionRules(policy("approval-required"), own);
  assert.strictEqual(actionFor(approval, `${own}_send_to_user`), "ask");
  assert.strictEqual(actionFor(approval, "t3-code-thread-team-beta_send_to_user"), "deny");
  assert.deepStrictEqual(
    openCodePermissionRules(policy("full-access")),
    fullAccess.slice(0, -2),
    "without a T3 MCP server the rules are unchanged",
  );
});
