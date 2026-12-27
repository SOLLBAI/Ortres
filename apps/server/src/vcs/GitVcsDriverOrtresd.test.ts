import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import * as OrtresdInternal from "../ortresd/OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "../ortresd/OrtresdInternalTestkit.ts";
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

const layerProxy = (
  readRemoteDetails: () => Effect.Effect<GitVcsDriver.GitRemoteStatusDetails>,
  calls: Array<string>,
  head: GitVcsDriver.GitStatusRemoteHead | null = {
    branchRef: "refs/heads/feature",
    upstreamRemoteName: "",
  },
) =>
  GitVcsDriver.layerOrtresdProxy.pipe(
    Layer.provide(
      Layer.effect(
        OrtresdInternal.OrtresdInternal,
        RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }),
      ).pipe(
        Layer.provide(
          OrtresdInternal.OrtresdInternalRpcs.toLayer({
            ...OrtresdInternalTestkit.tableDeferrals,
            "internal.ping": () => Effect.succeed("pong" as const),
            "internal.ticks": () => Stream.empty,
            "internal.vcs.streamBranchStatus": () => Stream.never,
            "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
            "internal.vcs.streamBranchChanges": () => Stream.never,
            "internal.vcs.readLocalStatus": () => Effect.die(deferral),
            "internal.vcs.readRemoteDetails": (input) =>
              Effect.sync(() => calls.push(`ortresd ${JSON.stringify(input)}`)).pipe(
                Effect.andThen(readRemoteDetails()),
              ),
            "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
            "internal.vcs.streamStatus": () => Stream.die(deferral),
            "internal.vcs.getStatus": () => Effect.die(deferral),
            "internal.vcs.refreshStatus": () => Effect.die(deferral),
            "internal.vcs.refreshLocalStatus": () => Effect.die(deferral),
            "internal.vcs.refreshPullRequestStatus": () => Effect.die(deferral),
            "internal.vcs.refreshAfterCheckout": () => Effect.die(deferral),
            "internal.projects.forgetRepositoryIdentities": () => Effect.succeed(null),
            "internal.lifecycle.publish": () => Effect.succeed(null),
            "internal.vcs.nodeRequests": () => Stream.never,
            "internal.vcs.answer": () => Effect.succeed(null),
          }),
        ),
      ),
    ),
    Layer.provide(
      Layer.mock(GitVcsDriver.GitVcsDriver)({
        readStatusRemoteHead: (_cwd, options) =>
          Effect.sync(() => {
            calls.push(`head ${options.refreshUpstream}`);
            return head;
          }),
        statusDetailsRemote: (_cwd, options) =>
          Effect.sync(() => {
            calls.push(`node ${JSON.stringify(options)}`);
            return details("node");
          }),
      }),
    ),
  );

const ortresdRead = (includeAheadOfDefault: boolean) =>
  `ortresd ${JSON.stringify({
    cwd: "/repo",
    includeAheadOfDefault,
    branchRef: "refs/heads/feature",
    upstreamRemoteName: "",
  })}`;

it.effect("fetches here, then has ortresd continue from what that read", () => {
  const calls: Array<string> = [];
  return Effect.gen(function* () {
    const git = yield* GitVcsDriver.GitVcsDriver;
    assert.deepStrictEqual(yield* git.statusDetailsRemote("/repo"), details("feature"));
    assert.deepStrictEqual(calls, ["head true", ortresdRead(true)]);
    calls.length = 0;
    yield* git.statusDetailsRemote("/repo", {
      refreshUpstream: false,
      includeAheadOfDefault: false,
    });
    assert.deepStrictEqual(calls, ["head false", ortresdRead(false)]);
  }).pipe(Effect.provide(layerProxy(() => Effect.succeed(details("feature")), calls)));
});

it.effect("answers outside a repository without asking ortresd", () => {
  const calls: Array<string> = [];
  return Effect.gen(function* () {
    const git = yield* GitVcsDriver.GitVcsDriver;
    const status = yield* git.statusDetailsRemote("/repo");
    assert.isFalse(status.isRepo);
    assert.deepStrictEqual(calls, ["head true"]);
  }).pipe(Effect.provide(layerProxy(() => Effect.succeed(details("feature")), calls, null)));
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
        "head true",
        ortresdRead(false),
        `node ${JSON.stringify({ includeAheadOfDefault: false, refreshUpstream: false })}`,
      ]);
    }
  }).pipe(Effect.provide(layerProxy(() => failures.shift() ?? Effect.die(deferral), calls)));
});

it.effect("reads here when ortresd never answers", () => {
  const calls: Array<string> = [];
  return Effect.gen(function* () {
    const git = yield* GitVcsDriver.GitVcsDriver;
    const read = yield* git.statusDetailsRemote("/repo").pipe(Effect.forkChild);
    yield* TestClock.adjust("34 seconds");
    assert.isUndefined(read.pollUnsafe());
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* Fiber.join(read), details("node"));
    assert.deepStrictEqual(calls.at(-1), `node ${JSON.stringify({ refreshUpstream: false })}`);
  }).pipe(Effect.provide(layerProxy(() => Effect.never, calls)));
});
