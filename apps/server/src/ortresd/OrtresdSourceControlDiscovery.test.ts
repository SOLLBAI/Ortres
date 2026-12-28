import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as SourceControlProviderRegistry from "../sourceControl/SourceControlProviderRegistry.ts";
import * as OrtresdSourceControlDiscovery from "./OrtresdSourceControlDiscovery.ts";

it.effect("answers with the repaired environment and drops claimed remotes on a rescan", () => {
  let forgotten = 0;
  return Effect.gen(function* () {
    const handlers = yield* OrtresdSourceControlDiscovery.makeHandlers;
    // Windows reads no login shell, so the variables are only reported.
    assert.deepStrictEqual(yield* handlers.sourceControlRefreshPath(), { PATH: "C:\\tools" });
    assert.strictEqual(forgotten, 0);
    assert.isNull(yield* handlers.sourceControlRescanned());
    assert.strictEqual(forgotten, 1);
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        NodeServices.layer,
        Layer.mock(SourceControlProviderRegistry.SourceControlProviderRegistry)({
          resolveLink: () => undefined,
          forgetUnknownRemotes: Effect.sync(() => void forgotten++),
        }),
        Layer.succeed(HostProcess.Platform, "win32"),
        Layer.succeed(HostProcess.Environment, { Path: "C:\\tools", OTHER: "kept here" }),
      ),
    ),
  );
});
