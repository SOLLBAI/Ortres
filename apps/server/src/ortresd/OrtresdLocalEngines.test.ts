import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  InferenceServerId,
  LocalEngineError,
  type ServerSettings,
  ServerSettingsError,
  type ServerSettingsPatch,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import { RpcTest } from "effect/rpc";

import * as InferenceServerRegistry from "../inference/InferenceServerRegistry.ts";
import * as LocalEngineManager from "../inference/LocalEngineManager.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdLocalEngines from "./OrtresdLocalEngines.ts";

const mine = InferenceServerId.make("mine");
const server = {
  displayName: "Mine",
  baseUrl: "http://127.0.0.1:1234/v1",
  apiKey: "not-for-ortresd",
  enabled: false,
  maxConcurrency: 2,
};
const environment = Layer.succeed(HostProcess.Environment, {
  PATH: "/opt/bin:/usr/bin",
  ORTRES_SIDECAR_SECRET: "not-for-ortresd",
});

const makeServices = (settingsFail = false) => {
  const settings: ServerSettings = {
    ...DEFAULT_SERVER_SETTINGS,
    inferenceServers: { [mine]: server },
  };
  const patches: ServerSettingsPatch[] = [];
  const refreshed: Array<InferenceServerId | undefined> = [];
  const layer = OrtresdLocalEngines.layerRegister.pipe(
    Layer.provideMerge(OrtresdLocalEngines.layer),
    Layer.provide(
      Layer.mock(Settings.ServerSettingsService)({
        getSettings: settingsFail
          ? Effect.fail(
              new ServerSettingsError({ settingsPath: "settings.json", operation: "read-file" }),
            )
          : Effect.succeed(settings),
        updateSettings: (patch) =>
          Effect.sync(() => {
            patches.push(patch);
            return settings;
          }),
      }),
    ),
    Layer.provide(
      Layer.mock(InferenceServerRegistry.InferenceServerRegistry)({
        refresh: (id) =>
          Effect.sync(() => {
            refreshed.push(id);
            return [];
          }),
      }),
    ),
    Layer.provideMerge(environment),
  );
  return { layer, patches, refreshed };
};

it.effect("dies until the registry is there, so ortresd sees no servers", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdLocalEngines.makeHandlers;
    const answer = yield* Effect.exit(handlers.localEngineSettings({ op: "get" }));
    assert.isTrue(Exit.isFailure(answer));
  }).pipe(Effect.provide(Layer.merge(OrtresdLocalEngines.layer, environment))),
);

it.effect("gives ortresd the repaired PATH and the servers, never a key", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdLocalEngines.makeHandlers;
    assert.deepStrictEqual(yield* handlers.localEngineSettings({ op: "get" }), {
      environment: { PATH: "/opt/bin:/usr/bin" },
      inferenceServers: [{ id: "mine", baseUrl: "http://127.0.0.1:1234/v1", enabled: false }],
    });
  }).pipe(Effect.provide(makeServices().layer)),
);

it.effect("turns a server on with the rest of its settings, adds one, and probes one", () => {
  const { layer, patches, refreshed } = makeServices();
  return Effect.gen(function* () {
    const { localEngineSettings } = yield* OrtresdLocalEngines.makeHandlers;
    assert.isNull(yield* localEngineSettings({ op: "enable", id: "mine" }));
    assert.isNull(yield* localEngineSettings({ op: "enable", id: "removed" }));
    const added = {
      displayName: "vLLM (Local)",
      baseUrl: "http://127.0.0.1:8000/v1",
      apiKey: "",
      enabled: true,
    };
    assert.isNull(yield* localEngineSettings({ op: "add", id: "local-vllm", server: added }));
    assert.deepStrictEqual(patches, [
      { inferenceServers: { [mine]: { ...server, enabled: true } } },
      { inferenceServers: { [InferenceServerId.make("local-vllm")]: added } },
    ]);
    assert.isNull(yield* localEngineSettings({ op: "refresh", id: "mine" }));
    assert.deepStrictEqual(refreshed, [mine]);
  }).pipe(Effect.provide(layer));
});

it.effect("adds nothing at an address it has, and nothing when it cannot read what it has", () => {
  const known = makeServices();
  const unread = makeServices(true);
  const add = {
    op: "add",
    id: "local-lm-studio",
    server: {
      displayName: "LM Studio (Local)",
      baseUrl: `${server.baseUrl}/`,
      apiKey: "",
      enabled: true,
    },
  };
  return Effect.gen(function* () {
    yield* Effect.gen(function* () {
      const { localEngineSettings } = yield* OrtresdLocalEngines.makeHandlers;
      assert.isNull(yield* localEngineSettings(add));
    }).pipe(Effect.provide(known.layer));
    assert.deepStrictEqual(known.patches, []);
    yield* Effect.gen(function* () {
      const { localEngineSettings } = yield* OrtresdLocalEngines.makeHandlers;
      assert.isTrue(Exit.isFailure(yield* Effect.exit(localEngineSettings(add))));
      assert.deepStrictEqual(yield* localEngineSettings({ op: "get" }), {
        environment: { PATH: "/opt/bin:/usr/bin" },
        inferenceServers: null,
      });
    }).pipe(Effect.provide(unread.layer));
    assert.deepStrictEqual(unread.patches, []);
  });
});

it.effect("runs no engine in a server ortresd did not start, and says why", () =>
  Effect.gen(function* () {
    const engines = yield* LocalEngineManager.LocalEngineManager;
    const error = yield* Effect.flip(engines.list({}));
    assert.strictEqual(
      error.message,
      "Local engines need Ortres's Rust server, which is not running here.",
    );
  }).pipe(
    Effect.provide(OrtresdLocalEngines.layerManager),
    Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: {} }))),
  ),
);

it.effect("passes requests on to ortresd, and runs nothing here when it does not answer", () =>
  Effect.gen(function* () {
    const asked: Array<unknown> = [];
    const refusal = new LocalEngineError({ kind: "ollama", message: "Ollama is not installed." });
    const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
      disableFatalDefects: true,
    }).pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...OrtresdInternalTestkit.tableDeferrals,
          ...OrtresdInternalTestkit.vcsDeferrals,
          "internal.localEngines.getLogs": (input) =>
            Effect.sync(() => {
              asked.push(input);
              return { kind: input.kind, lines: ["ready"] };
            }),
          "internal.localEngines.control": () => Effect.fail(refusal),
        }),
      ),
    );
    const engines = yield* LocalEngineManager.LocalEngineManager.pipe(
      Effect.provide(
        OrtresdLocalEngines.layerManagerProxy.pipe(
          Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
        ),
      ),
    );
    assert.deepStrictEqual(yield* engines.getLogs({ kind: "ollama", limit: undefined }), {
      kind: "ollama",
      lines: ["ready"],
    });
    assert.deepStrictEqual(asked, [{ kind: "ollama" }]);
    const refused = yield* Effect.flip(engines.control({ kind: "ollama", action: "start" }));
    assert.strictEqual(refused.message, refusal.message);
    const unanswered = yield* Effect.flip(engines.update({ kind: "ollama" }));
    assert.strictEqual(unanswered.kind, "ollama");
    assert.strictEqual(unanswered.message, "The local engines did not answer. Try again.");
  }).pipe(Effect.scoped),
);
