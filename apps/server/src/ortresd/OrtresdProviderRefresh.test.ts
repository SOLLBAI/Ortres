import { assert, it } from "@effect/vitest";
import { ProviderDriverKind, ProviderInstanceId, type ServerProvider } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as OrtresdProviderRefresh from "./OrtresdProviderRefresh.ts";

const instanceId = ProviderInstanceId.make("codex");
const provider: ServerProvider = {
  instanceId,
  driver: ProviderDriverKind.make("codex"),
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
};

it.effect("does the registry's part of a refresh, and tells ortresd why it failed", () =>
  Effect.gen(function* () {
    const calls: Array<string> = [];
    const call = (name: string) =>
      Effect.sync(() => {
        calls.push(name);
        return [provider];
      });
    let signedOut = false;
    const instance = {
      instanceId,
      refreshModels: () =>
        signedOut ? Effect.fail({ detail: "Signed out." }) : call("models").pipe(Effect.asVoid),
    };
    const instances = { listInstances: Effect.succeed([instance]) } as never;
    const refresh = yield* OrtresdProviderRefresh.OrtresdProviderRefresh;
    const handlers = yield* OrtresdProviderRefresh.makeHandlers;
    const early = yield* Effect.exit(handlers.providerRefreshRun({}));
    assert.strictEqual(early._tag, "Failure");
    yield* refresh.register({
      registry: {
        refresh: () => call("all"),
        refreshInstance: () => call("one"),
        refreshWorkspaceSnapshot: ({ scanCwd }: { scanCwd: string }) => call(`scan ${scanCwd}`),
        invalidateModelCaches: () => call("caches"),
        refreshModelCatalog: call("catalog"),
      } as never,
      instances,
      secrets: {} as never,
      settings: Effect.die("not asked"),
      workspaceScanDirectory: (cwd) => Effect.succeed(`${cwd}/main`),
    });

    yield* handlers.providerRefreshPrepare({ modelCatalogOnly: true, refreshModels: true });
    yield* handlers.providerRefreshPrepare({ refreshModels: true });
    assert.deepEqual(calls.splice(0), ["catalog", "caches"]);

    const all = yield* handlers.providerRefreshRun({ refreshModels: true });
    assert.deepEqual(all, { providers: [provider], catalogs: {} });
    assert.deepEqual(calls.splice(0), ["all", "models", "one"]);
    yield* handlers.providerRefreshRun({ instanceId, cwd: "/w" });
    assert.deepEqual(calls.splice(0), ["scan /w/main"]);
    const omitted = yield* handlers.providerRefreshRun({ omitProviders: true });
    assert.deepEqual(omitted, { providers: [] });

    signedOut = true;
    assert.deepEqual(yield* handlers.providerRefreshRun({ refreshModels: true }), {
      failed: {
        _tag: "ProviderSetupError",
        instanceId,
        operation: "refresh-models",
        detail: "Signed out.",
      },
    });
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        OrtresdProviderRefresh.layer,
        Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
          listInstances: Effect.succeed([]),
        }),
      ),
    ),
  ),
);
