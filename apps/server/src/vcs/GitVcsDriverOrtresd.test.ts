import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";

import * as OrtresdInternal from "../ortresd/OrtresdInternal.ts";
import * as GitVcsDriver from "./GitVcsDriver.ts";

const deferral = { _tag: "OrtresdDefer" };

const details = (branch: string): GitVcsDriver.GitRemoteStatusDetails => ({
  isRepo: true,
  hasPrimaryRemote: true,
  defaultBranch: "main",
  isDefaultBranch: branch === "main",
  branch,
  upstreamRef: `origin/${branch}`,
  hasUpstream: true,
  aheadCount: 1,
  behindCount: 2,
  aheadOfDefaultCount: 3,
});

type RemoteRead = { readonly cwd: string; readonly includeAheadOfDefault: boolean };

const layerProxy = (
  readRemoteDetails: (input: RemoteRead) => Effect.Effect<GitVcsDriver.GitRemoteStatusDetails>,
  calls: Array<string>,
) =>
  GitVcsDriver.layerOrtresdProxy.pipe(
    Layer.provide(
      Layer.effect(
        OrtresdInternal.OrtresdInternal,
        RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }),
      ).pipe(
        Layer.provide(
          OrtresdInternal.OrtresdInternalRpcs.toLayer({
            "internal.ping": () => Effect.succeed("pong" as const),
            "internal.ticks": () => Stream.empty,
            "internal.vcs.streamBranchStatus": () => Stream.never,
            "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
            "internal.vcs.streamBranchChanges": () => Stream.never,
            "internal.vcs.readLocalStatus": () => Effect.die(deferral),
            "internal.vcs.readRemoteDetails": (input) =>
              Effect.sync(() => calls.push(`ortresd ${input.includeAheadOfDefault}`)).pipe(
                Effect.andThen(readRemoteDetails(input)),
              ),
          }),
        ),
      ),
    ),
    Layer.provide(
      Layer.mock(GitVcsDriver.GitVcsDriver)({
        refreshStatusUpstream: () => Effect.sync(() => void calls.push("fetch")),
        statusDetailsRemote: (_cwd, options) =>
          Effect.sync(() => {
            calls.push(`node ${JSON.stringify(options)}`);
            return details("node");
          }),
      }),
    ),
  );

it.effect("fetches here, then reads remote details from ortresd", () => {
  const calls: Array<string> = [];
  return Effect.gen(function* () {
    const git = yield* GitVcsDriver.GitVcsDriver;
    assert.deepStrictEqual(yield* git.statusDetailsRemote("/repo"), details("feature"));
    assert.deepStrictEqual(calls, ["fetch", "ortresd true"]);
    calls.length = 0;
    yield* git.statusDetailsRemote("/repo", {
      refreshUpstream: false,
      includeAheadOfDefault: false,
    });
    // Without a refresh, nothing fetches.
    assert.deepStrictEqual(calls, ["ortresd false"]);
  }).pipe(Effect.provide(layerProxy(() => Effect.succeed(details("feature")), calls)));
});

it.effect("reads here, without fetching twice, what ortresd defers or fails", () => {
  const calls: Array<string> = [];
  const failures = [Effect.die(deferral), Effect.die("ortresd went away")];
  return Effect.gen(function* () {
    const git = yield* GitVcsDriver.GitVcsDriver;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      calls.length = 0;
      assert.deepStrictEqual(
        yield* git.statusDetailsRemote("/repo", { includeAheadOfDefault: false }),
        details("node"),
      );
      assert.deepStrictEqual(calls, [
        "fetch",
        "ortresd false",
        `node ${JSON.stringify({ includeAheadOfDefault: false, refreshUpstream: false })}`,
      ]);
    }
  }).pipe(Effect.provide(layerProxy(() => failures.shift() ?? Effect.die(deferral), calls)));
});
