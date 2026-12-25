import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import {
  OrchestrationV2ProviderSession,
  OrchestrationV2ProviderThread,
  ProviderInstanceId,
  ProviderSessionId,
  type ProviderTurnId,
  ThreadId,
} from "@ortres/contracts";
import {
  AcpRegistryAdapterV2Driver,
  AcpRegistryDriver,
} from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as ProviderLatestVersions from "@ortres/provider-core/server/ProviderLatestVersions";
import * as OpenCodeRuntime from "@ortres/provider-opencode/server/OpenCodeRuntime";
import * as OpenCodeServerLedger from "@ortres/provider-opencode/server/OpenCodeServerLedger";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { makeTurnInput } from "../orchestration-v2/Adapters/AcpAdapterV2.testkit.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as OrtresdAcpSessions from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** A built ortresd. Without it there is nothing to compare this server's sessions with. */
const ortresdPath = process.env.ORTRESD_BIN;

const instanceId = ProviderInstanceId.make("acp-agent");
const threadId = ThreadId.make("thread-both-runtimes");
const modelSelection = { instanceId, model: "default" } as const;
const decodeHeader = Schema.decodeUnknownEffect(
  Schema.fromJsonString(Schema.Struct({ ortresdUrl: Schema.String, secret: Schema.String })),
);

const startOrtresd = Effect.gen(function* () {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  // Its input stays open: ortresd ends with it.
  const child = yield* spawner.spawn(
    ChildProcess.make(ortresdPath!, ["--attach"], { stdin: Stream.never, stderr: "ignore" }),
  );
  const line = yield* child.stdout.pipe(
    Stream.decodeText(),
    Stream.splitLines,
    Stream.runHead,
    Effect.map(Option.getOrThrow),
  );
  return yield* decodeHeader(line.replace("ORTRESD_ATTACH ", ""));
});

const layerInOrtresd = Layer.unwrap(
  Effect.map(startOrtresd, ({ ortresdUrl, secret }) =>
    OrtresdAcpSessions.layer.pipe(
      Layer.provide([
        OrtresdInternal.layer({ url: ortresdUrl, secret: Redacted.make(secret) }),
        SqlitePersistence.layerMemory,
      ]),
    ),
  ),
);

const decodeSettings = Schema.decodeEffect(AcpRegistrySettings);

const throughWire = <S extends Schema.Codec<unknown, unknown>>(schema: S) => {
  const decode = Schema.decodeUnknownSync(Schema.toCodecJson(schema));
  return (value: unknown) => decode(OrtresdAcpSessions.wireJson(value));
};
const readEvent = throughWire(ProviderAdapter.ProviderAdapterV2Event);
const readThread = throughWire(OrchestrationV2ProviderThread);
const readSession = throughWire(OrchestrationV2ProviderSession);

/** A UUID, or the message id the OpenCode adapter makes for a prompt. */
const UUID = /[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|msg_[0-9A-Za-z]+/g;

/** `run` without what differs from one run to the next: times, random ids and the folder. */
const comparable = (run: unknown, cwd: string): Record<string, unknown> => {
  const ids = new Map<string, string>();
  const text = JSON.stringify(run, (key, item: unknown) =>
    /At$/.test(key) && item !== null ? "<time>" : item,
  );
  return JSON.parse(
    text.replaceAll(JSON.stringify(cwd).slice(1, -1), ".").replace(UUID, (id) => {
      if (!ids.has(id)) ids.set(id, `<id ${ids.size}>`);
      return ids.get(id)!;
    }),
  );
};

const mockAgent = (environment: Record<string, string>) =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    return yield* AcpRegistryAdapterV2Driver.create({
      instanceId,
      displayName: "Mock agent",
      environment: Object.entries(environment).map(([name, value]) => ({
        name,
        value,
        sensitive: false,
      })),
      enabled: true,
      config: yield* decodeSettings({
        source: "local",
        commandPath: process.execPath,
        commandArgs: [path.resolve(import.meta.dirname, "../../scripts/acp-mock-agent.ts")],
      }),
    });
  });

/**
 * A `kilo` that answers `--version` and serves one recorded turn: it asks a permission and ends
 * when that is answered.
 */
const FAKE_KILO = `
const http = require("node:http");
if (process.argv.includes("--version")) {
  console.log("7.10.0");
  process.exit(0);
}
if (!process.argv.includes("serve")) process.exit(1);
const id = "ses_kilo";
const session = { id, time: { created: 1, updated: 1 } };
const streams = new Set();
let prompt = "msg_user";
const push = (type, properties) => {
  for (const stream of streams) stream.write("data: " + JSON.stringify({ type, properties }) + "\\n\\n");
};
const message = (messageId, role, time, parentID) =>
  push("message.updated", {
    sessionID: id,
    info: { id: messageId, sessionID: id, role, time, ...(parentID ? { parentID } : {}) },
  });
const status = (type) => push("session.status", { sessionID: id, status: { type } });
const answer = (method, path, body) => {
  if (path.endsWith("/prompt_async")) {
    prompt = body.messageID ?? prompt;
    message(prompt, "user", { created: 1 });
    status("busy");
    push("permission.asked", {
      id: "per_1", sessionID: id, permission: "bash", patterns: ["ls"], always: [], metadata: {},
    });
    return null;
  }
  if (method === "POST" && path.includes("per_1")) {
    push("permission.replied", { sessionID: id, requestID: "per_1", reply: "once" });
    message("msg_assistant", "assistant", { created: 2 }, prompt);
    push("message.part.updated", {
      sessionID: id,
      part: {
        id: "prt_text", sessionID: id, messageID: "msg_assistant",
        type: "text", text: "Hello", time: { start: 2, end: 3 },
      },
    });
    message("msg_assistant", "assistant", { created: 2, completed: 3 }, prompt);
    status("idle");
    push("session.idle", { sessionID: id });
    return true;
  }
  if (path === "/global/health") return { healthy: true, version: "7.10.0" };
  if (path === "/session" || path === "/session/" + id) return session;
  if (path.endsWith("/children") || path.endsWith("/message") || path === "/command") return [];
  return {};
};
const server = http.createServer((request, response) => {
  const path = new URL(request.url, "http://localhost").pathname;
  if (path === "/event") {
    response.writeHead(200, { "content-type": "text/event-stream" });
    response.flushHeaders();
    streams.add(response);
    response.on("close", () => streams.delete(response));
    return;
  }
  let text = "";
  request.on("data", (chunk) => (text += chunk));
  request.on("end", () => {
    const result = answer(request.method, path, text ? JSON.parse(text) : {});
    response.writeHead(200, { "content-type": "application/json" });
    response.end(JSON.stringify(result));
  });
});
server.listen(0, "127.0.0.1", () =>
  console.log("opencode server listening on http://127.0.0.1:" + server.address().port),
);
`;

/** The fake's command: a `kilo` by name, which is what moves an instance to `kilo serve`. */
const fakeKilo = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const folder = yield* fileSystem.makeTempDirectoryScoped();
  const script = path.join(folder, "fake-kilo.cjs");
  yield* fileSystem.writeFileString(script, FAKE_KILO);
  if ((yield* HostProcess.Platform) === "win32") {
    const command = path.join(folder, "kilo.cmd");
    yield* fileSystem.writeFileString(
      command,
      `@"${process.execPath}" "%~dp0fake-kilo.cjs" %*\r\n`,
    );
    return command;
  }
  const command = path.join(folder, "kilo");
  yield* fileSystem.writeFileString(
    command,
    `#!/bin/sh\nexec "${process.execPath}" "${script}" "$@"\n`,
  );
  yield* fileSystem.chmod(command, 0o755);
  return command;
});

const kiloAgent = (command: string) =>
  Effect.gen(function* () {
    const instance = yield* AcpRegistryDriver.create({
      instanceId,
      displayName: "Kilo Code",
      // A value of the user's own also keeps Ortres from listing models with the fake.
      environment: [{ name: "KILO_CONFIG_CONTENT", value: "{}", sensitive: false }],
      enabled: true,
      config: yield* decodeSettings({
        source: "local",
        commandPath: command,
        commandArgs: ["acp"],
      }),
    });
    return instance.orchestrationAdapter;
  });

const runTurn = Effect.fn("runTurn")(function* <E, R>(
  makeAdapter: Effect.Effect<ProviderAdapter.ProviderAdapterV2["Service"], E, R>,
  selection: typeof modelSelection | { readonly instanceId: ProviderInstanceId; model: string },
  /** Stops the turn when it asks a permission, instead of accepting. */
  interrupt = false,
) {
  const cwd = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
  const adapter = yield* makeAdapter;
  const runtimePolicy = {
    runtimeMode: "approval-required",
    interactionMode: "default",
    cwd,
  } as const;
  const session = yield* adapter.openSession({
    threadId,
    providerSessionId: ProviderSessionId.make("provider-session-both"),
    modelSelection: selection,
    runtimePolicy,
  });
  const events: Array<ProviderAdapter.ProviderAdapterV2Event> = [];
  const providerThread = yield* session.ensureThread({
    threadId,
    modelSelection: selection,
    runtimePolicy,
  });
  const started = yield* session
    .startTurn({
      ...makeTurnInput({
        threadId,
        providerThread,
        instanceId,
        runtimePolicy,
        now: DateTime.makeUnsafe("2026-12-24T10:00:00.000Z"),
        messageText: "Say hello",
      }),
      modelSelection: selection,
    })
    .pipe(Effect.result);
  let providerTurnId: ProviderTurnId | undefined;
  if (started._tag === "Success") {
    yield* session.events.pipe(
      Stream.takeUntil((event) => event.type === "turn.terminal"),
      Stream.runForEach((event) => {
        events.push(event);
        if (event.type === "provider_turn.updated") providerTurnId = event.providerTurn.id;
        if (event.type !== "runtime_request.updated" || event.runtimeRequest.status !== "pending") {
          return Effect.void;
        }
        return interrupt
          ? session
              .interruptTurn({ providerThread, providerTurnId: providerTurnId! })
              .pipe(Effect.forkScoped, Effect.asVoid)
          : session
              .respondToRuntimeRequest({
                requestId: event.runtimeRequest.id,
                decision: "accept",
              })
              .pipe(Effect.ignore);
      }),
    );
  }
  const snapshot = yield* session.readThreadSnapshot({ providerThread }).pipe(Effect.result);
  return comparable(
    {
      members: Object.keys(session)
        .filter((key) => session[key as keyof typeof session] !== undefined)
        .sort(),
      canResumeAfterRestart: session.canResumeAfterRestart,
      providerSession: readSession(session.providerSession),
      providerThread: readThread(providerThread),
      started:
        started._tag === "Success" ? "started" : [started.failure._tag, started.failure.message],
      events: events.map(readEvent),
      snapshot:
        snapshot._tag === "Success"
          ? { ...snapshot.success, providerThread: readThread(snapshot.success.providerThread) }
          : snapshot.failure._tag,
    },
    cwd,
  );
}, Effect.scoped);

const layerServices = Layer.mergeAll(
  AcpRegistrySupport.layerFromHost.pipe(Layer.provide(FetchHttpClient.layer)),
  IdAllocator.layer,
  Layer.succeed(
    ProviderEventLoggers.ProviderEventLoggers,
    ProviderEventLoggers.NoOpProviderEventLoggers,
  ),
).pipe(
  Layer.provideMerge(TestProviderHost.layer()),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);

const layerKilo = Layer.mergeAll(
  OpenCodeRuntime.layer.pipe(Layer.provide(OpenCodeServerLedger.layerTest)),
  Layer.mock(ProviderLatestVersions.ProviderLatestVersions)({}),
  FetchHttpClient.layer,
).pipe(Layer.provideMerge(layerServices));

/** How opening a session fails, or that it does not. */
const openSessionOutcome = (environment: Record<string, string>) =>
  Effect.gen(function* () {
    const cwd = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
    const adapter = yield* mockAgent(environment);
    const opened = yield* adapter
      .openSession({
        threadId,
        providerSessionId: ProviderSessionId.make("provider-session-both"),
        modelSelection,
        runtimePolicy: { runtimeMode: "approval-required", interactionMode: "default", cwd },
      })
      .pipe(Effect.result);
    return comparable(
      opened._tag === "Success"
        ? { outcome: "opened" }
        : { outcome: opened.failure._tag, message: opened.failure.message },
      cwd,
    );
  }).pipe(Effect.scoped);

/** Signs in from Settings with the mock agent's method, answering its page with `action`. */
const signInFromSettings = (action: "accept" | "decline") =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    const instance = yield* AcpRegistryDriver.create({
      instanceId,
      displayName: "Mock agent",
      environment: [
        { name: "T3_ACP_AUTH_METHOD_ID", value: "test", sensitive: false },
        { name: "T3_ACP_REQUIRE_AUTH", value: "1", sensitive: false },
        { name: "T3_ACP_SIGN_IN_URL", value: "https://example.com/sign-in", sensitive: false },
      ],
      enabled: true,
      config: yield* decodeSettings({
        source: "local",
        commandPath: process.execPath,
        commandArgs: [path.resolve(import.meta.dirname, "../../scripts/acp-mock-agent.ts")],
      }),
    });
    const auth = instance.auth!;
    yield* auth.start("test-owner", Effect.void, "test");
    const seen: Array<unknown> = [];
    yield* auth.subscribe("test-owner").pipe(
      Stream.takeUntil((state) => state.phase === "succeeded" || state.phase === "failed"),
      Stream.runForEach((state) => {
        const interaction = state.interaction;
        if (interaction?.type !== "browser") {
          if (state.phase === "succeeded" || state.phase === "failed") {
            seen.push({ phase: state.phase, message: state.message });
          }
          return Effect.void;
        }
        seen.push({ interaction });
        return auth.respond!("test-owner", {
          instanceId,
          flowId: state.flowId!,
          interactionId: interaction.id,
          response: { type: "browser", action },
        }).pipe(Effect.asVoid);
      }),
    );
    return seen;
  }).pipe(Effect.scoped);

describe.skipIf(ortresdPath === undefined)("ACP sessions in this server and in ortresd", () => {
  it.live.each([
    ["an answer", {}],
    ["a tool call with an approval", { T3_ACP_EMIT_TOOL_CALLS: "1" }],
    ["text between tool calls", { T3_ACP_EMIT_INTERLEAVED_ASSISTANT_TOOL_CALLS: "1" }],
    ["plans, diffs and terminals", { T3_ACP_EMIT_V2_FIDELITY: "1" }],
    ["a prompt that fails", { T3_ACP_FAIL_PROMPT: "1" }],
    ["a question", { T3_ACP_EMIT_ELICITATION: "1" }],
    ["an unnamed tool", { T3_ACP_EMIT_GENERIC_TOOL_PLACEHOLDERS: "1" }],
    ["a tool that runs on beside the answer", { T3_ACP_EMIT_BACKGROUND_TOOL_DURING_ANSWER: "1" }],
    ["updates of another session", { T3_ACP_EMIT_FOREIGN_SESSION_UPDATES: "1" }],
  ] as ReadonlyArray<readonly [string, Record<string, string>]>)(
    "gives the same events for %s",
    ([, environment]) =>
      Effect.gen(function* () {
        const run = runTurn(mockAgent(environment), modelSelection);
        const here = yield* run.pipe(Effect.provide(McpProviderSessions.layer));
        const there = yield* run.pipe(Effect.provide(layerInOrtresd));
        assert.deepStrictEqual(there, here);
        assert.notDeepEqual(here.events, []);
      }).pipe(Effect.provide(layerServices)),
  );

  it.live("gives the same events for a turn that is stopped", () =>
    Effect.gen(function* () {
      const run = runTurn(mockAgent({ T3_ACP_EMIT_TOOL_CALLS: "1" }), modelSelection, true);
      const here = yield* run.pipe(Effect.provide(McpProviderSessions.layer));
      const there = yield* run.pipe(Effect.provide(layerInOrtresd));
      assert.deepStrictEqual(there, here);
      assert.notDeepEqual(here.events, []);
    }).pipe(Effect.provide(layerServices)),
  );

  it.live("signs in the same way when a session asks for it", () =>
    Effect.gen(function* () {
      const run = runTurn(
        mockAgent({ T3_ACP_AUTH_METHOD_ID: "test", T3_ACP_REQUIRE_AUTH: "1" }),
        modelSelection,
      );
      const here = yield* run.pipe(Effect.provide(McpProviderSessions.layer));
      const there = yield* run.pipe(Effect.provide(layerInOrtresd));
      assert.deepStrictEqual(there, here);
      assert.strictEqual(here.started, "started");
    }).pipe(Effect.provide(layerServices)),
  );

  // Both wait out the real startup limit of 90 seconds, at the same time, within the project's 120:
  // with one coordinator, the second agent would start only after the first gave up.
  it.live("gives up on a sign-in that never finishes in the same words", () =>
    Effect.gen(function* () {
      const open = openSessionOutcome({
        T3_ACP_AUTH_METHOD_ID: "test",
        T3_ACP_REQUIRE_AUTH: "1",
        T3_ACP_HANG_AUTHENTICATE: "1",
      }).pipe(Effect.provide(AcpRegistryRuntimeCoordinator.layer, { local: true }));
      const [here, there] = yield* Effect.all(
        [
          open.pipe(Effect.provide(McpProviderSessions.layer)),
          open.pipe(Effect.provide(layerInOrtresd)),
        ],
        { concurrency: 2 },
      );
      assert.deepStrictEqual(there, here);
      assert.notStrictEqual(here.outcome, "opened");
    }).pipe(Effect.scoped, Effect.provide(layerServices)),
  );

  it.live.each(["accept", "decline"] as const)(
    "signs in from Settings the same way when the page is answered with %s",
    (action) =>
      Effect.gen(function* () {
        const run = signInFromSettings(action);
        const here = yield* run.pipe(Effect.provide(McpProviderSessions.layer));
        const there = yield* run.pipe(Effect.provide(layerInOrtresd));
        assert.deepStrictEqual(there, here);
        assert.strictEqual(here.length, 2);
      }).pipe(Effect.scoped, Effect.provide(layerKilo)),
  );

  it.live("gives the same events for a Kilo turn that asks a permission", () =>
    Effect.gen(function* () {
      const command = yield* fakeKilo;
      const run = runTurn(kiloAgent(command), { instanceId, model: "free/coder" });
      const here = yield* run.pipe(Effect.provide(McpProviderSessions.layer));
      const there = yield* run.pipe(Effect.provide(layerInOrtresd));
      assert.deepStrictEqual(there, here);
      assert.strictEqual(here.started, "started");
      assert.notDeepEqual(here.events, []);
    }).pipe(Effect.scoped, Effect.provide(layerKilo)),
  );
});
