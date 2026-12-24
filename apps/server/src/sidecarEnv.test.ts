// @effect-diagnostics nodeBuiltinImport:off -- The test asks a real child process what it inherited.
import * as NodeChildProcess from "node:child_process";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { mergeProviderInstanceEnvironment } from "@ortres/provider-core/server/instanceEnvironment";
import { applyOrtresEnvAliases } from "@ortres/shared/ortresEnv";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";

import * as OrtresdInternal from "./ortresd/OrtresdInternal.ts";
import { SidecarConfig } from "./sidecar.ts";
import { layerSidecarEnv, takeSidecarEnv } from "./sidecarEnv.ts";

const NAMES = [
  "ORTRES_SIDECAR_SECRET",
  "ORTRES_ORTRESD_URL",
  "T3CODE_SIDECAR_SECRET",
  "T3CODE_ORTRESD_URL",
];

const fakeEnv = (): NodeJS.ProcessEnv => {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    ORTRES_SIDECAR_SECRET: "fake-sidecar-secret",
    ORTRES_ORTRESD_URL: "ws://127.0.0.1:1/internal",
  };
  delete env.T3CODE_SIDECAR_SECRET;
  delete env.T3CODE_ORTRESD_URL;
  applyOrtresEnvAliases(env, () => undefined);
  return env;
};

/** The sidecar names a child spawned the way providers are sees. Names only, never values. */
const inheritedByProvider = (env: NodeJS.ProcessEnv) =>
  mergeProviderInstanceEnvironment([], env).pipe(
    Effect.map((childEnv) => {
      const script = `process.stdout.write(JSON.stringify(${JSON.stringify(NAMES)}.filter((name) => process.env[name] !== undefined)))`;
      return JSON.parse(
        NodeChildProcess.spawnSync(process.execPath, ["-e", script], {
          env: childEnv,
          encoding: "utf8",
        }).stdout,
      ) as ReadonlyArray<string>;
    }),
    Effect.provide(NodeServices.layer),
  );

describe("sidecarEnv", () => {
  it.effect("keeps ortresd's secret and address away from provider processes", () =>
    Effect.gen(function* () {
      const env = fakeEnv();
      // Without the removal a provider process receives all of them, under both names.
      expect(yield* inheritedByProvider(env)).toEqual(NAMES);
      takeSidecarEnv(env);
      expect(yield* inheritedByProvider(env)).toEqual([]);
    }),
  );

  it.effect("still gives this server the removed values through Config", () =>
    Effect.gen(function* () {
      const taken = takeSidecarEnv(fakeEnv());
      const [internal, sidecar] = yield* Effect.all([
        OrtresdInternal.OrtresdInternalConfig,
        SidecarConfig,
      ]).pipe(Effect.provide(layerSidecarEnv(taken)));
      expect(Option.map(internal, ({ url }) => url)).toEqual(
        Option.some("ws://127.0.0.1:1/internal"),
      );
      expect(Option.map(internal, ({ secret }) => Redacted.value(secret))).toEqual(
        Option.some("fake-sidecar-secret"),
      );
      expect(Option.map(sidecar.secret, Redacted.value)).toEqual(
        Option.some("fake-sidecar-secret"),
      );
    }),
  );

  it("takes nothing from a server that runs alone", () => {
    expect(takeSidecarEnv({ PATH: "/bin" })).toEqual({});
  });
});
