import { assert, it } from "@effect/vitest";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import type { OpencodeClient } from "@opencode-ai/sdk/v2";
import { ProviderInstanceId, ProviderSessionId, ThreadId } from "@ortres/contracts";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as ProviderLatestVersions from "@ortres/provider-core/server/ProviderLatestVersions";
import * as OpenCodeRuntime from "@ortres/provider-opencode/server/OpenCodeRuntime";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientResponse from "effect/http/HttpClientResponse";

import { AcpRegistrySessionHost } from "./AcpRegistrySessionHost.ts";
import * as AcpRegistrySupport from "./AcpRegistrySupport.ts";
import { AcpRegistryDriver } from "./driver.ts";
import { KILO_CONFIG_CONTENT_ENV } from "./kiloContextLimits.ts";
import { KILO_ACP_ENV, runsKiloServe, withoutKiloSnapshots } from "./kiloServe.ts";

const kilo = {
  ...AcpRegistryDriver.defaultConfig(),
  source: "local" as const,
  commandPath: "C:\\tools\\bin\\kilo.exe",
  commandArgs: ["acp"],
};

it("runs only a plain local `kilo acp` on the shared server", () => {
  assert.isTrue(runsKiloServe({ config: kilo, environment: [] }));
  assert.isTrue(runsKiloServe({ config: { ...kilo, commandPath: "kilo" }, environment: [] }));
  assert.isFalse(
    runsKiloServe({ config: { ...kilo, commandArgs: ["acp", "--pure"] }, environment: [] }),
  );
  assert.isFalse(
    runsKiloServe({ config: { ...kilo, commandPath: "/bin/opencode" }, environment: [] }),
  );
  assert.isFalse(
    runsKiloServe({
      config: kilo,
      environment: [{ name: KILO_ACP_ENV, value: "1", sensitive: false }],
    }),
  );
});

it("turns Kilo's snapshots off, keeping the user's config", () => {
  const config = (value?: string) =>
    withoutKiloSnapshots(value === undefined ? {} : { [KILO_CONFIG_CONTENT_ENV]: value })[
      KILO_CONFIG_CONTENT_ENV
    ];
  assert.strictEqual(config(), '{"snapshot":false}');
  assert.strictEqual(config('{"model":"a/b"}'), '{"snapshot":false,"model":"a/b"}');
  assert.strictEqual(config('{"snapshot":true}'), '{"snapshot":true}');
  assert.strictEqual(config("not json"), "not json");
});

it.effect("resumes threads started over ACP on one server, as the same driver", () => {
  const starts: Array<NodeJS.ProcessEnv | undefined> = [];
  const read: string[] = [];
  const moved: string[] = [];
  const client = {
    event: {
      subscribe: async (_input: unknown, options?: { readonly signal?: AbortSignal }) => ({
        stream: {
          [Symbol.asyncIterator]: () => ({
            next: () =>
              new Promise((resolve) =>
                options?.signal?.addEventListener(
                  "abort",
                  () => resolve({ done: true, value: undefined }),
                  { once: true },
                ),
              ),
          }),
        },
      }),
    },
    session: {
      get: async ({ sessionID }: { sessionID: string }) => {
        read.push(sessionID);
        const directory = sessionID === "ses_second" ? "/an/older/folder" : "/one/shared/folder/";
        return { data: { id: sessionID, directory, time: { created: 1, updated: 1 } } };
      },
      update: async () => ({ data: {} }),
      children: async () => ({ data: [] }),
      messages: async () => ({ data: [] }),
      status: async () => ({ data: {} }),
      abort: async () => ({ data: true }),
    },
  } as unknown as OpencodeClient;
  return Effect.gen(function* () {
    const instanceId = ProviderInstanceId.make("kilo-code");
    const instance = yield* AcpRegistryDriver.create({
      instanceId,
      displayName: "Kilo Code",
      // A value of the user's own also keeps Ortres from listing models with the fake path.
      environment: [{ name: KILO_CONFIG_CONTENT_ENV, value: "{}", sensitive: false }],
      enabled: true,
      config: kilo,
    });
    assert.strictEqual(instance.driverKind, "acpRegistry");
    assert.strictEqual(
      instance.continuationIdentity.continuationKey,
      "acpRegistry:instance:kilo-code",
    );
    const policy = ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
      runtimeMode: "full-access",
      interactionMode: "default",
      cwd: "/one/shared/folder",
    });
    const modelSelection = { instanceId, model: "free/coder" };
    const drivers: string[] = [];
    for (const nativeId of ["ses_first", "ses_second"]) {
      const threadId = ThreadId.make(`thread-${nativeId}`);
      const session = yield* instance.orchestrationAdapter.openSession({
        threadId,
        providerSessionId: ProviderSessionId.make(`session-${nativeId}`),
        modelSelection,
        runtimePolicy: policy,
      });
      assert.isTrue(session.willShareProcessWith?.("/one/shared/folder"));
      const started = yield* session.ensureThread({
        threadId,
        modelSelection,
        runtimePolicy: policy,
        existingProviderThread: {
          driver: instance.driverKind,
          nativeThreadRef: { driver: instance.driverKind, nativeId, strength: "strong" },
        } as never,
      });
      drivers.push(`${started.driver} ${started.nativeThreadRef?.driver}`);
    }
    assert.deepStrictEqual(read, ["ses_first", "ses_second"]);
    assert.deepStrictEqual(drivers, ["acpRegistry acpRegistry", "acpRegistry acpRegistry"]);
    assert.deepStrictEqual(moved, [
      '{"sessionID":"ses_second","destination":{"directory":"/one/shared/folder"}}',
    ]);
    assert.strictEqual(starts.length, 1);
    assert.strictEqual(starts[0]?.[KILO_CONFIG_CONTENT_ENV], '{"snapshot":false}');
  }).pipe(
    Effect.scoped,
    Effect.provide(
      Layer.mergeAll(
        IdAllocator.layer,
        McpProviderSessions.layer,
        Layer.succeed(
          HttpClient.HttpClient,
          HttpClient.make((request) => {
            if (request.url.endsWith("/move-session") && request.body._tag === "Uint8Array") {
              moved.push(new TextDecoder().decode(request.body.body));
            }
            return Effect.succeed(
              HttpClientResponse.fromWeb(request, new Response(null, { status: 204 })),
            );
          }),
        ),
        Layer.mock(AcpRegistrySupport.AcpRegistryCatalog)({}),
        Layer.mock(ProviderLatestVersions.ProviderLatestVersions)({}),
        Layer.succeed(
          ProviderEventLoggers.ProviderEventLoggers,
          ProviderEventLoggers.NoOpProviderEventLoggers,
        ),
        Layer.mock(OpenCodeRuntime.OpenCodeRuntime)({
          runOpenCodeCommand: () => Effect.succeed({ stdout: "7.10.0\n", stderr: "", code: 0 }),
          startOpenCodeServerProcess: ({ environment }) =>
            Effect.sync(() => {
              starts.push(environment);
              return {
                url: "http://127.0.0.1:4096",
                version: "7.10.0",
                isRunning: Effect.succeed(true),
                exitCode: Effect.never,
              };
            }),
          createOpenCodeSdkClient: () => client,
        }),
        TestProviderHost.layer({ runBackgroundWork: false }),
      ).pipe(Layer.provideMerge(Layer.merge(NodeServices.layer, NodeCrypto.layer))),
    ),
  );
});

/** What a session run by another process has: nothing the adapter answers from its memory. */
const hostedSession = (started: unknown[]) =>
  ({
    sharedProcessKey: "acpRegistry:kilo-code:serve",
    events: Stream.never,
    startTurn: (turn: unknown) => Effect.sync(() => void started.push(turn)),
  }) as unknown as ProviderAdapter.ProviderAdapterV2SessionRuntime;

const createWithHost = (
  input: { readonly inferenceServerId?: string },
  hosts: Array<NodeJS.ProcessEnv>,
  started: unknown[],
) =>
  AcpRegistryDriver.create({
    instanceId: ProviderInstanceId.make("kilo-code"),
    displayName: "Kilo Code",
    environment: [],
    enabled: true,
    config: kilo,
    ...(input as object),
  }).pipe(
    Effect.provideService(HostProcess.Environment, { PATH: "/bin", [KILO_ACP_ENV]: "1" }),
    Effect.provide(
      Layer.mergeAll(
        IdAllocator.layer,
        McpProviderSessions.layer,
        Layer.mock(AcpRegistrySupport.AcpRegistryCatalog)({}),
        Layer.mock(ProviderLatestVersions.ProviderLatestVersions)({}),
        Layer.mock(OpenCodeRuntime.OpenCodeRuntime)({
          createOpenCodeSdkClient: () => ({}) as never,
        }),
        Layer.succeed(
          HttpClient.HttpClient,
          HttpClient.make(() => Effect.never),
        ),
        Layer.succeed(
          ProviderEventLoggers.ProviderEventLoggers,
          ProviderEventLoggers.NoOpProviderEventLoggers,
        ),
        Layer.succeed(AcpRegistrySessionHost, {
          host: ({ adapter, hostEnvironment }) =>
            Effect.sync(() => {
              hosts.push(hostEnvironment);
              return { ...adapter, openSession: () => Effect.succeed(hostedSession(started)) };
            }),
        }),
        TestProviderHost.layer({ runBackgroundWork: false }),
      ).pipe(Layer.provideMerge(Layer.merge(NodeServices.layer, NodeCrypto.layer))),
    ),
  );

it.effect("lets a host run its sessions, with what the OpenCode adapter answers itself", () => {
  const hosts: Array<NodeJS.ProcessEnv> = [];
  const started: unknown[] = [];
  return Effect.gen(function* () {
    const instance = yield* createWithHost({}, hosts, started);
    const session = yield* instance.orchestrationAdapter.openSession({} as never);
    assert.isTrue(session.willShareProcessWith?.("/another/folder"));
    yield* session.resumeTurn!({ messageId: "message" } as never);
    assert.deepInclude(started[0], { resume: true });
    // The host chooses between ACP and `serve` again, and must find what was found here.
    assert.deepStrictEqual(hosts, [{ PATH: "/bin" }]);
  }).pipe(Effect.scoped);
});

it.effect("keeps an instance with an inference server in this process", () => {
  const hosts: Array<NodeJS.ProcessEnv> = [];
  return Effect.gen(function* () {
    yield* createWithHost({ inferenceServerId: "rtx" }, hosts, []);
    assert.deepStrictEqual(hosts, []);
  }).pipe(Effect.scoped);
});
