import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import {
  OrchestrationV2ProviderSession,
  OrchestrationV2ProviderThread,
  ProviderInstanceId,
  ProviderSessionId,
  ThreadId,
} from "@ortres/contracts";
import { AcpRegistryAdapterV2Driver } from "@ortres/provider-acp-registry/server";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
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

const UUID = /[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/g;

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

const runTurn = Effect.fn("runTurn")(function* (environment: Record<string, string>) {
  const path = yield* Path.Path;
  const cwd = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
  const adapter = yield* AcpRegistryAdapterV2Driver.create({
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
  const runtimePolicy = {
    runtimeMode: "approval-required",
    interactionMode: "default",
    cwd,
  } as const;
  const session = yield* adapter.openSession({
    threadId,
    providerSessionId: ProviderSessionId.make("provider-session-both"),
    modelSelection,
    runtimePolicy,
  });
  const events: Array<ProviderAdapter.ProviderAdapterV2Event> = [];
  const providerThread = yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });
  const started = yield* session
    .startTurn(
      makeTurnInput({
        threadId,
        providerThread,
        instanceId,
        runtimePolicy,
        now: DateTime.makeUnsafe("2026-12-24T10:00:00.000Z"),
        messageText: "Say hello",
      }),
    )
    .pipe(Effect.result);
  if (started._tag === "Success") {
    yield* session.events.pipe(
      Stream.takeUntil((event) => event.type === "turn.terminal"),
      Stream.runForEach((event) => {
        events.push(event);
        return event.type === "runtime_request.updated" && event.runtimeRequest.status === "pending"
          ? session
              .respondToRuntimeRequest({
                requestId: event.runtimeRequest.id,
                decision: "accept",
              })
              .pipe(Effect.ignore)
          : Effect.void;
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
        const here = yield* runTurn(environment).pipe(Effect.provide(McpProviderSessions.layer));
        const there = yield* runTurn(environment).pipe(Effect.provide(layerInOrtresd));
        assert.deepStrictEqual(there, here);
        assert.notDeepEqual(here.events, []);
      }).pipe(Effect.provide(layerServices)),
  );
});
