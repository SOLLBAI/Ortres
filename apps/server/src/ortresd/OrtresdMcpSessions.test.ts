import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { ProviderInstanceId, EnvironmentId, ThreadId } from "@ortres/contracts";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";

import * as ServerConfig from "../config.ts";
import { ThreadsOwner } from "../orchestration-v2/ThreadsOwner.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdMcpSessions from "./OrtresdMcpSessions.ts";

const threadId = ThreadId.make("thread-1");
const page = { html: "<p>Page</p>", title: "Page", height: 400 };
const reference = {
  attachmentId: "page",
  title: "Page",
  height: 400,
  heights: [[320, 500]] as const,
};
const private_ = "private text";
type Handlers = Parameters<typeof OrtresdInternalTestkit.serveFake>[1];

/** The store of a server whose threads `owner` runs, and all it sent to ortresd. */
const storeOf = Effect.fn("storeOf")(function* (
  owner: "node" | "ortresd",
  handlers: Handlers = {},
) {
  const calls: Array<readonly [string, unknown]> = [];
  const took =
    <A>(method: string, answer: A) =>
    (payload: unknown) =>
      Effect.sync(() => {
        calls.push([method, payload]);
        return answer;
      });
  const ortresd = yield* OrtresdInternalTestkit.serveFake(
    {},
    {
      "internal.mcpSessions.recordHtmlRender": took("recordHtmlRender", null),
      "internal.mcpSessions.takeHtmlRender": took("takeHtmlRender", true),
      "internal.mcpSessions.toolResultEpoch": took("toolResultEpoch", 7),
      "internal.mcpSessions.recordToolResult": took("recordToolResult", null),
      ...handlers,
    },
  );
  const services = yield* Layer.build(
    OrtresdMcpSessions.layer.pipe(
      Layer.provide(Layer.succeed(ThreadsOwner, owner)),
      Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-mcp-" })),
      Layer.provide(NodeServices.layer),
      Layer.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: ortresd.environment }))),
    ),
  );
  return {
    store: Context.get(services, McpProviderSessions.McpProviderSessions),
    calls,
    sockets: ortresd.sockets,
  };
});

const collectWarnings = () => {
  const warnings: Array<string> = [];
  const logger = Logger.make(({ logLevel, message }) => {
    if (logLevel === "Warn") warnings.push(JSON.stringify(message));
  });
  return { warnings, layer: Logger.layer([logger], { mergeWithExisting: false }) };
};

describe("OrtresdMcpSessions", () => {
  it.live(
    "keeps the sessions here and asks ortresd nothing while this server runs the agents",
    () =>
      Effect.gen(function* () {
        const { store, calls, sockets } = yield* storeOf("node");
        yield* store.recordHtmlRender(threadId, page, reference);
        assert.deepStrictEqual(yield* store.takeHtmlRender(threadId, page), reference);
        assert.strictEqual(yield* store.toolResultEpoch(threadId), 0);
        yield* store.recordToolResult(threadId, "send_to_user", {}, { sentMessage: "Hello" });
        assert.deepStrictEqual(yield* store.takeToolResult(threadId, "send_to_user", {}), {
          sentMessage: "Hello",
        });
        assert.deepStrictEqual(calls, []);
        assert.strictEqual(sockets(), 0);
      }).pipe(Effect.scoped),
  );

  it.live("tells ortresd what a tool did when ortresd runs the agents", () =>
    Effect.gen(function* () {
      const { store, calls } = yield* storeOf("ortresd");
      yield* store.recordHtmlRender(threadId, { ...page, path: undefined }, reference);
      assert.strictEqual(yield* store.takeHtmlRender(threadId, page, reference), reference);
      const epoch = yield* store.toolResultEpoch(threadId);
      assert.strictEqual(epoch, 7);
      yield* store.recordToolResult(
        threadId,
        "send_to_user",
        { message: "Hello", title: undefined, half: "\ud83d" },
        { sentMessage: "Hello" },
        { providerSessionId: "credential-1", epoch },
      );
      assert.deepStrictEqual(calls, [
        ["recordHtmlRender", { threadId, ...page, reference }],
        ["takeHtmlRender", { threadId, reference }],
        ["toolResultEpoch", { threadId }],
        [
          "recordToolResult",
          {
            threadId,
            toolName: "send_to_user",
            input: { message: "Hello", half: "\ufffd" },
            output: { sentMessage: "Hello" },
            providerSessionId: "credential-1",
            epoch: 7,
          },
        ],
      ]);
    }).pipe(Effect.scoped),
  );

  it.live("refuses what only the process of the agents may do", () =>
    Effect.gen(function* () {
      const { store, calls } = yield* storeOf("ortresd");
      const refused: ReadonlyArray<Effect.Effect<unknown>> = [
        store.set({
          environmentId: EnvironmentId.make("environment-1"),
          threadId,
          providerSessionId: "credential-1",
          providerInstanceId: ProviderInstanceId.make("agent"),
          endpoint: "http://127.0.0.1:1/mcp",
          authorizationHeader: "Bearer test",
          browserToolsAvailable: false,
        }),
        store.read(threadId),
        store.clear(threadId),
        store.takeHtmlRender(threadId, page),
        store.takeToolResult(threadId, "send_to_user", {}),
        store.clearToolResults(threadId),
      ];
      for (const call of refused) {
        const exit = yield* Effect.exit(call);
        assert.isTrue(Exit.isFailure(exit) && Cause.hasDies(exit.cause));
      }
      assert.deepStrictEqual(calls, []);
    }).pipe(Effect.scoped),
  );

  it.live("does not hold a tool's answer, and logs none of its text", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      const { store } = yield* storeOf("ortresd", {
        "internal.mcpSessions.toolResultEpoch": () => Effect.never,
        "internal.mcpSessions.recordToolResult": () => Effect.never,
        "internal.mcpSessions.recordHtmlRender": ({ html }) => Effect.die(`Unreadable: ${html}`),
      });
      const input = { message: private_ };
      const { epoch } = yield* Effect.all(
        {
          epoch: store.toolResultEpoch(threadId),
          // `McpHttpServer` records from a finalizer.
          recorded: Effect.uninterruptible(
            store.recordToolResult(threadId, "send_to_user", input, { sentMessage: private_ }),
          ),
          rendered: store.recordHtmlRender(threadId, { ...page, html: private_ }, reference),
        },
        { concurrency: "unbounded" },
      );
      assert.strictEqual(epoch, Number.MAX_SAFE_INTEGER);
      assert.strictEqual(log.warnings.length, 3);
      assert.isFalse(log.warnings.some((warning) => warning.includes(private_)));
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });

  it.live("stops waiting when the tool is interrupted", () =>
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>();
      const { store } = yield* storeOf("ortresd", {
        "internal.mcpSessions.toolResultEpoch": () =>
          Deferred.succeed(asked, undefined).pipe(Effect.andThen(Effect.never)),
      });
      const fiber = yield* Effect.forkChild(store.toolResultEpoch(threadId));
      yield* Deferred.await(asked);
      yield* Fiber.interrupt(fiber);
      const exit = yield* Fiber.await(fiber);
      assert.isTrue(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause));
    }).pipe(Effect.scoped),
  );
});
