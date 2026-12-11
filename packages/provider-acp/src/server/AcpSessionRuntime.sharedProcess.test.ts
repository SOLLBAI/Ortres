import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as EffectAcpSchema from "effect-acp/compat";
import { ThreadId } from "@ortres/contracts";
import type { McpProviderSessionConfig } from "@ortres/provider-core/server/mcpSession";

import * as AcpSessionRuntime from "./AcpSessionRuntime.ts";
import { acpMcpContext } from "./adapter.ts";

// A minimal ACP agent: numbered sessions, and a prompt that reports on its own session and on
// a session nobody opened before it answers.
const AGENT = String.raw`
let next = 0;
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const chunk = (sessionId, text) => send({
  method: "session/update",
  params: { sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } } },
});
let buffer = "";
process.stdin.on("data", (data) => {
  buffer += data;
  let index;
  while ((index = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    const { id, method, params } = JSON.parse(line);
    if (method === "initialize") {
      send({ id, result: { protocolVersion: 1, agentCapabilities: { loadSession: false }, authMethods: [] } });
    } else if (method === "session/new") {
      send({ id, result: { sessionId: "session-" + ++next } });
    } else if (method === "session/prompt") {
      chunk(params.sessionId, "reply for " + params.sessionId);
      chunk("ghost", "reply for nobody");
      send({ id, result: { stopReason: "end_turn" } });
    } else if (method === "session/close") {
      send({ id, result: {} });
    } else if (id !== undefined) {
      send({ id, error: { code: -32601, message: "Method not found" } });
    }
  }
});
`;

// Any existing directory other than the default `process.cwd()`.
const OTHER_DIRECTORY = import.meta.dirname;

/** Real spawns, counted. */
const countingSpawner = Effect.gen(function* () {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  let spawns = 0;
  const directories: Array<string | undefined> = [];
  return {
    spawns: () => spawns,
    /** The working directory of each spawn, in order. */
    directories: () => directories,
    layer: Layer.succeed(
      ChildProcessSpawner.ChildProcessSpawner,
      ChildProcessSpawner.make((command) => {
        spawns += 1;
        directories.push(
          (command as { readonly options?: { readonly cwd?: string } }).options?.cwd,
        );
        return spawner.spawn(command);
      }),
    ),
  };
});

const openSession = (
  scope: Scope.Scope,
  spawnerLayer: Layer.Layer<ChildProcessSpawner.ChildProcessSpawner>,
  sharedProcesses: AcpSessionRuntime.AcpSharedProcessPool | undefined,
  cwd: string = process.cwd(),
) =>
  Effect.gen(function* () {
    const context = yield* Layer.buildWithScope(
      AcpSessionRuntime.layer({
        // As the registry resolves it: the spawn carries the session's directory too.
        spawn: { command: process.execPath, args: ["-e", AGENT], cwd },
        cwd,
        clientInfo: { name: "t3-code-test", version: "0.0.0" },
        ...(sharedProcesses === undefined ? {} : { sharedProcesses }),
      }).pipe(Layer.provide(Layer.merge(spawnerLayer, SecureRandom.layerWebCrypto))),
      scope,
    );
    const runtime = yield* Effect.service(AcpSessionRuntime.AcpSessionRuntime).pipe(
      Effect.provide(context),
    );
    const raw: Array<EffectAcpSchema.SessionNotification> = [];
    yield* runtime.handleSessionUpdate((notification) =>
      Effect.sync(() => {
        raw.push(notification);
      }),
    );
    const started = yield* runtime.start();
    return { runtime, raw, sessionId: started.sessionId };
  });

const promptText = (runtime: AcpSessionRuntime.AcpSessionRuntime["Service"]) =>
  Effect.gen(function* () {
    yield* runtime.prompt({ prompt: [{ type: "text", text: "hello" }] });
    yield* runtime.drainEvents;
  });

const contentOf = (runtime: AcpSessionRuntime.AcpSessionRuntime["Service"]) =>
  Effect.gen(function* () {
    const queue = yield* Queue.unbounded<string>();
    yield* runtime.getEvents().pipe(
      Stream.runForEach((event) =>
        event._tag === "ContentDelta"
          ? Queue.offer(queue, event.text)
          : event._tag === "EventStreamBarrier"
            ? Deferred.succeed(event.acknowledge, undefined)
            : Effect.void,
      ),
      Effect.forkScoped,
    );
    return queue;
  });

const rawText = (notifications: ReadonlyArray<EffectAcpSchema.SessionNotification>) =>
  notifications.flatMap((notification) =>
    notification.update.sessionUpdate === "agent_message_chunk" &&
    notification.update.content.type === "text"
      ? [`${notification.sessionId}:${notification.update.content.text}`]
      : [],
  );

describe("AcpSessionRuntime shared process", () => {
  it.live("routes each session's updates to its own runtime on one shared process", () =>
    Effect.gen(function* () {
      const counter = yield* countingSpawner;
      const pool = AcpSessionRuntime.makeSharedProcessPool("test");
      const scopeA = yield* Scope.make();
      const scopeB = yield* Scope.make();
      const a = yield* openSession(scopeA, counter.layer, pool);
      const b = yield* openSession(scopeB, counter.layer, pool, OTHER_DIRECTORY);

      // Two worktrees, one process, started in neither so it never holds one open.
      expect(counter.spawns()).toBe(1);
      expect(counter.directories()).toHaveLength(1);
      expect(counter.directories()[0]).toBeDefined();
      expect([process.cwd(), OTHER_DIRECTORY]).not.toContain(counter.directories()[0]);
      expect(a.sessionId).not.toBe(b.sessionId);
      expect(a.runtime.sharedProcessKey).toBeDefined();
      expect(a.runtime.sharedProcessKey).toBe(b.runtime.sharedProcessKey);

      const contentA = yield* contentOf(a.runtime);
      const contentB = yield* contentOf(b.runtime);
      yield* promptText(a.runtime);
      yield* promptText(b.runtime);

      expect(rawText(a.raw)).toEqual([`${a.sessionId}:reply for ${a.sessionId}`]);
      expect(rawText(b.raw)).toEqual([`${b.sessionId}:reply for ${b.sessionId}`]);
      expect(yield* Queue.takeAll(contentA)).toEqual([`reply for ${a.sessionId}`]);
      expect(yield* Queue.takeAll(contentB)).toEqual([`reply for ${b.sessionId}`]);

      // One session closing leaves the process to the other.
      yield* Scope.close(scopeA, Exit.void);
      yield* promptText(b.runtime);
      expect(rawText(b.raw)).toHaveLength(2);
      expect(counter.spawns()).toBe(1);
      yield* Scope.close(scopeB, Exit.void);

      // The last session leaving stopped the process; the next session starts a new one.
      const scopeC = yield* Scope.make();
      yield* openSession(scopeC, counter.layer, pool);
      expect(counter.spawns()).toBe(2);
      yield* Scope.close(scopeC, Exit.void);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("never puts two sessions of one directory on the same process", () =>
    Effect.gen(function* () {
      const counter = yield* countingSpawner;
      const pool = AcpSessionRuntime.makeSharedProcessPool("test");
      const scope = yield* Scope.make();
      const first = yield* openSession(scope, counter.layer, pool);
      const firstKey = first.runtime.sharedProcessKey;
      expect(firstKey).toBeDefined();
      // Admission can ask the same question the pool answers when it opens a session.
      expect(pool.canJoin(firstKey!, process.cwd())).toBe(false);
      expect(pool.canJoin(firstKey!, OTHER_DIRECTORY)).toBe(true);
      const sameDirectory = yield* openSession(scope, counter.layer, pool);
      expect(counter.spawns()).toBe(2);
      expect(sameDirectory.runtime.sharedProcessKey).not.toBe(first.runtime.sharedProcessKey);

      // Another directory joins the first process; a third still joins one of the two.
      const elsewhere = yield* openSession(scope, counter.layer, pool, OTHER_DIRECTORY);
      expect(counter.spawns()).toBe(2);
      expect(elsewhere.runtime.sharedProcessKey).toBe(first.runtime.sharedProcessKey);
      expect(pool.canJoin(firstKey!, OTHER_DIRECTORY)).toBe(true);
      yield* Scope.close(scope, Exit.void);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("puts two m3-native sessions of one directory on one process", () =>
    Effect.gen(function* () {
      const counter = yield* countingSpawner;
      const pool = AcpSessionRuntime.makeSharedProcessPool("test", {
        isolateDirectories: false,
      });
      const scope = yield* Scope.make();
      const first = yield* openSession(scope, counter.layer, pool);
      const firstKey = first.runtime.sharedProcessKey;
      expect(firstKey).toBeDefined();
      // Admission asks the pool the same question; one folder may share for this flavor.
      expect(pool.canJoin(firstKey!, process.cwd())).toBe(true);
      const sameDirectory = yield* openSession(scope, counter.layer, pool);
      expect(counter.spawns()).toBe(1);
      expect(sameDirectory.runtime.sharedProcessKey).toBe(firstKey);
      yield* Scope.close(scope, Exit.void);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("starts one process per session without a pool", () =>
    Effect.gen(function* () {
      const counter = yield* countingSpawner;
      const scope = yield* Scope.make();
      const a = yield* openSession(scope, counter.layer, undefined);
      const b = yield* openSession(scope, counter.layer, undefined);
      expect(counter.spawns()).toBe(2);
      expect(a.runtime.sharedProcessKey).toBeUndefined();
      expect(b.runtime.sharedProcessKey).toBeUndefined();
      yield* Scope.close(scope, Exit.void);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it("gives each thread its own MCP-over-ACP serverId on a shared process", () => {
    const context = (threadId: string) =>
      acpMcpContext(
        {
          threadId: ThreadId.make(threadId),
          endpoint: "http://127.0.0.1:1/mcp",
          authorizationHeader: "Bearer test",
        } as McpProviderSessionConfig,
        { command: process.execPath, entrypoint: undefined },
        false,
        false,
        undefined,
        true,
      );
    const serverId = (threadId: string) => {
      const [server] = context(threadId).acpServers;
      return server !== undefined && "serverId" in server ? server.serverId : undefined;
    };
    expect(serverId("thread-a")).toBeDefined();
    expect(serverId("thread-a")).not.toBe(serverId("thread-b"));
  });
});
