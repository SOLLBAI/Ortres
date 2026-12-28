import { assert, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as Settings from "../serverSettings.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import * as OrtresdOrchestrationHost from "./OrtresdOrchestrationHost.ts";

const layerNoHubs = Layer.mock(UsageLimitSources.UsageLimitSources)({
  current: Effect.succeed([]),
});

it.effect("changes the settings for ortresd without answering a secret", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdOrchestrationHost.makeHandlers;
    const override = { worktreeSubmodules: "none" as const };
    const updated = yield* handlers.orchestrationUpdateSettings({
      projectSettingsOverrides: { "project-1": override },
    });
    assert.deepEqual(updated.projectSettingsOverrides, { "project-1": override });
    const settings = yield* Settings.ServerSettingsService;
    const stored = yield* settings.getSettings;
    assert.deepEqual(stored.projectSettingsOverrides["project-1" as never], override);
    assert.notInclude(JSON.stringify(updated), "hidden-value");
    const refused = yield* Effect.exit(
      handlers.orchestrationUpdateSettings({ projectSettingsOverrides: "hidden-value" }),
    );
    assert.isTrue(Exit.isFailure(refused));
    if (Exit.isFailure(refused)) assert.notInclude(Cause.pretty(refused.cause), "hidden-value");
  }).pipe(
    Effect.provide(
      Layer.merge(
        layerNoHubs,
        Settings.layerTest({
          providerInstances: {
            codex: {
              driver: "codex",
              environment: [{ name: "KEY", value: "hidden-value", sensitive: true }],
            },
          } as never,
        }),
      ),
    ),
  ),
);

it.effect("answers no reset time for an endpoint without a hub", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdOrchestrationHost.makeHandlers;
    const ask = { driver: "codex", endpoint: "https://hub.test", model: null };
    assert.isNull(yield* handlers.orchestrationUsageLimitResetAt(ask));
  }).pipe(Effect.provide(Layer.merge(layerNoHubs, Settings.layerTest()))),
);
