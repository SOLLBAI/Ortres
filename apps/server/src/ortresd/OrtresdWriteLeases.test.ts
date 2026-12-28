import { assert, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Semaphore from "effect/Semaphore";
import * as TestClock from "effect/testing/TestClock";

import { withWorkspaceLease } from "../workspace/workspaceLease.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

/** One shared-config lock for every repository, as one repository's writes see it. */
const makeLeases = Effect.gen(function* () {
  const lock = Semaphore.makeUnsafe(1);
  /** The workspace lease of the checkout, which a switch holds for its whole write. */
  const checkout = Semaphore.makeUnsafe(1);
  const files = {
    library: Semaphore.makeUnsafe(1),
    agentProfiles: Semaphore.makeUnsafe(1),
    keybindings: Semaphore.makeUnsafe(1),
    settings: Semaphore.makeUnsafe(1),
  };
  const invalidated: Array<string> = [];
  /** Each claim of a status fetch, and how it was settled once the claim ended. */
  const claims: Array<{ cwd: string; remote: string; settled: boolean | undefined }> = [];
  /** While open, a status fetch is running and a claim waits for it, as the driver's does. */
  const running = yield* Deferred.make<void>();
  yield* Deferred.succeed(running, undefined);
  const statusFetch = { running };
  const leases = yield* OrtresdWriteLeases.make({
    withFileLock: (name, effect) => files[name].withPermit(effect),
    resolveRepository: (cwd) =>
      cwd === "/not-a-repo" ? Effect.die("No supported VCS repository") : Effect.void,
    withSharedConfigLock: (_cwd, effect) => lock.withPermit(effect),
    withWorkspaceLease: (cwd, effect) => withWorkspaceLease(`terminal:${cwd}`, effect),
    withCheckoutLease: (cwd, effect) =>
      cwd === "/not-a-repo"
        ? Effect.die("No supported VCS repository")
        : checkout.withPermit(effect),
    invalidateRefs: (cwd) => Effect.sync(() => void invalidated.push(cwd)),
    claimStatusFetch: (cwd, remote, fetchedAll) =>
      Deferred.await(statusFetch.running).pipe(
        Effect.andThen(
          Effect.sync(() => {
            const claim = { cwd, remote, settled: undefined as boolean | undefined };
            claims.push(claim);
            return claim;
          }),
        ),
        Effect.flatMap((claim) =>
          Effect.addFinalizer(() =>
            Effect.sync(() => {
              claim.settled = fetchedAll();
            }),
          ),
        ),
      ),
  });
  /** What this server's own config write does: wait for the lock. */
  const nodeWrite = lock.withPermit(Effect.succeed("node wrote"));
  /** What this server's own ref switch does: hold the workspace lease, then the config lock. */
  const nodeSwitch = checkout.withPermit(lock.withPermit(Effect.succeed("node switched")));
  const nodeFileWrite = (name: OrtresdWriteLeases.FileLock) =>
    files[name].withPermit(Effect.succeed("node wrote"));
  return { leases, invalidated, nodeWrite, nodeSwitch, nodeFileWrite, claims, statusFetch };
});

it.effect("a held lease makes this server's config writes wait until it is given back", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeWrite } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" });
    const write = yield* Effect.forkChild(nodeWrite);
    yield* Effect.yieldNow;
    assert.isUndefined(write.pollUnsafe());
    yield* leases.release("a");
    assert.strictEqual(yield* Fiber.join(write), "node wrote");
    assert.deepStrictEqual(invalidated, ["/repo"]);
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("an acquisition waits for this server's write, and two leases wait for each other", () =>
  Effect.gen(function* () {
    const { leases } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" });
    const second = yield* Effect.forkChild(
      leases.acquire({ leaseId: "b", cwd: "/repo", lock: "config" }),
    );
    yield* Effect.yieldNow;
    assert.isUndefined(second.pollUnsafe());
    yield* leases.release("a");
    assert.strictEqual(yield* Fiber.join(second), null);
    yield* leases.release("b");
  }),
);

it.effect("a lease without a lock is answered at once and still drops the caches", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeWrite } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/new", lock: "none" });
    assert.strictEqual(yield* nodeWrite, "node wrote");
    yield* leases.release("a");
    assert.deepStrictEqual(invalidated, ["/new"]);
  }),
);

it.effect("a folder that is not a repository holds nothing, so ortresd hands back", () =>
  Effect.gen(function* () {
    const { leases } = yield* makeLeases;
    const exit = yield* Effect.exit(
      leases.acquire({ leaseId: "a", cwd: "/not-a-repo", lock: "config" }),
    );
    assert.isTrue(Exit.isFailure(exit));
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a repository lease takes no lock but is given only for a repository", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeWrite } = yield* makeLeases;
    const refused = yield* Effect.exit(
      leases.acquire({ leaseId: "a", cwd: "/not-a-repo", lock: "repository" }),
    );
    assert.isTrue(Exit.isFailure(refused));
    yield* leases.acquire({ leaseId: "b", cwd: "/repo", lock: "repository" });
    assert.strictEqual(yield* nodeWrite, "node wrote");
    yield* leases.release("b");
    assert.deepStrictEqual(invalidated, ["/repo"]);
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a give-back that overtakes its acquisition cancels it", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeWrite } = yield* makeLeases;
    yield* leases.release("a");
    const exit = yield* Effect.exit(leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" }));
    assert.isTrue(Exit.isFailure(exit));
    assert.deepStrictEqual(invalidated, []);
    assert.strictEqual(yield* nodeWrite, "node wrote");
  }),
);

it.effect("a give-back while the lock is awaited ends that acquisition", () =>
  Effect.gen(function* () {
    const { leases, nodeWrite } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" });
    const waiting = yield* Effect.forkChild(
      Effect.exit(leases.acquire({ leaseId: "b", cwd: "/repo", lock: "config" })),
    );
    yield* Effect.yieldNow;
    yield* leases.release("b");
    assert.isTrue(Exit.isFailure(yield* Fiber.join(waiting)));
    yield* leases.release("a");
    assert.strictEqual(yield* nodeWrite, "node wrote");
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a lease ortresd stops renewing expires, and renewals keep it", () =>
  Effect.gen(function* () {
    const { leases, nodeWrite } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" });
    for (let i = 0; i < 4; i++) {
      yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL_MILLIS / 2);
      assert.isTrue(yield* leases.renew("a"));
    }
    const write = yield* Effect.forkChild(nodeWrite);
    yield* Effect.yieldNow;
    assert.isUndefined(write.pollUnsafe());
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL_MILLIS * 2);
    assert.strictEqual(yield* Fiber.join(write), "node wrote");
    assert.isFalse(yield* leases.renew("a"));
  }),
);

it.effect("an acquisition gives up after its timeout", () =>
  Effect.gen(function* () {
    const { leases } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "config" });
    const waiting = yield* Effect.forkChild(
      Effect.exit(leases.acquire({ leaseId: "b", cwd: "/repo", lock: "config" })),
    );
    for (let i = 0; i < 4; i++) {
      yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL_MILLIS / 2);
      yield* leases.renew("a");
    }
    assert.isTrue(Exit.isFailure(yield* Fiber.join(waiting)));
    yield* leases.release("a");
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a pull lease claims the remote's status fetch and settles it as the pull ended", () =>
  Effect.gen(function* () {
    const { leases, claims, invalidated } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "pull", remote: "origin" });
    assert.deepStrictEqual(claims, [{ cwd: "/repo", remote: "origin", settled: undefined }]);
    yield* leases.release("a", { ok: true, fetchedUpstreamOnly: false });
    assert.isTrue(claims[0]?.settled);
    assert.deepStrictEqual(invalidated, ["/repo"]);

    // Only the upstream fetched, a failed pull, or no outcome: the status fetch still runs.
    const outcomes: Array<OrtresdWriteLeases.PullOutcome> = [
      { ok: true, fetchedUpstreamOnly: true },
      { ok: false, fetchedUpstreamOnly: false },
      {},
    ];
    for (const [index, outcome] of outcomes.entries()) {
      const leaseId = `b${index}`;
      yield* leases.acquire({ leaseId, cwd: "/repo", lock: "pull", remote: "origin" });
      yield* leases.release(leaseId, outcome);
      assert.isFalse(claims[index + 1]?.settled);
    }
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a pull lease waits for a running status fetch before it is held", () =>
  Effect.gen(function* () {
    const { leases, claims, statusFetch } = yield* makeLeases;
    statusFetch.running = yield* Deferred.make<void>();
    const acquiring = yield* Effect.forkChild(
      leases.acquire({ leaseId: "a", cwd: "/repo", lock: "pull", remote: "origin" }),
    );
    yield* Effect.yieldNow;
    assert.isUndefined(acquiring.pollUnsafe());
    yield* Deferred.succeed(statusFetch.running, undefined);
    assert.strictEqual(yield* Fiber.join(acquiring), null);
    assert.strictEqual(claims.length, 1);
    yield* leases.release("a", { ok: true, fetchedUpstreamOnly: false });
  }),
);

it.effect("a pull lease needs a remote and a repository", () =>
  Effect.gen(function* () {
    const { leases, claims } = yield* makeLeases;
    const noRemote = yield* Effect.exit(
      leases.acquire({ leaseId: "a", cwd: "/repo", lock: "pull" }),
    );
    assert.isTrue(Exit.isFailure(noRemote));
    const notRepo = yield* Effect.exit(
      leases.acquire({ leaseId: "b", cwd: "/not-a-repo", lock: "pull", remote: "origin" }),
    );
    assert.isTrue(Exit.isFailure(notRepo));
    assert.deepStrictEqual(claims, []);
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a pull lease that lapses lets the claimed status fetch run", () =>
  Effect.gen(function* () {
    const { leases, claims } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "pull", remote: "origin" });
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL_MILLIS * 2);
    assert.isFalse(claims[0]?.settled);
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a checkout lease holds the workspace lease, and config leases nest inside it", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeWrite, nodeSwitch } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/repo", lock: "checkout" });
    // A config write elsewhere in the repository is not blocked by the checkout lease alone.
    assert.strictEqual(yield* nodeWrite, "node wrote");
    const switching = yield* Effect.forkChild(nodeSwitch);
    yield* leases.acquire({ leaseId: "b", cwd: "/repo", lock: "config" });
    yield* leases.release("b");
    yield* Effect.yieldNow;
    assert.isUndefined(switching.pollUnsafe());
    yield* leases.release("a");
    assert.strictEqual(yield* Fiber.join(switching), "node switched");
    assert.deepStrictEqual(invalidated, ["/repo", "/repo"]);
    const refused = yield* Effect.exit(
      leases.acquire({ leaseId: "c", cwd: "/not-a-repo", lock: "checkout" }),
    );
    assert.isTrue(Exit.isFailure(refused));
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a file lease holds only its own files, needs no repository and drops no ref cache", () =>
  Effect.gen(function* () {
    const { leases, invalidated, nodeFileWrite, nodeWrite } = yield* makeLeases;
    for (const [lock, other] of [
      ["library", "agentProfiles"],
      ["agentProfiles", "library"],
      ["keybindings", "library"],
      ["settings", "library"],
    ] as const) {
      yield* leases.acquire({ leaseId: lock, cwd: "", lock });
      assert.strictEqual(yield* nodeWrite, "node wrote");
      assert.strictEqual(yield* nodeFileWrite(other), "node wrote");
      const write = yield* Effect.forkChild(nodeFileWrite(lock));
      yield* Effect.yieldNow;
      assert.isUndefined(write.pollUnsafe());
      yield* leases.release(lock);
      assert.strictEqual(yield* Fiber.join(write), "node wrote");
    }
    assert.deepStrictEqual(invalidated, []);
    assert.strictEqual(yield* leases.size, 0);
  }),
);

it.effect("a workspace lease excludes Node's own on the folder and needs no repository", () =>
  Effect.gen(function* () {
    const { leases, invalidated } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "/not-a-repository", lock: "workspace" });
    const other = withWorkspaceLease("terminal:/other", Effect.succeed("ran"));
    assert.strictEqual(yield* other, "ran");
    const restore = yield* Effect.forkChild(
      withWorkspaceLease("terminal:/not-a-repository", Effect.succeed("restored")),
    );
    yield* Effect.yieldNow;
    assert.isUndefined(restore.pollUnsafe());
    yield* leases.release("a");
    assert.strictEqual(yield* Fiber.join(restore), "restored");
    assert.deepStrictEqual(invalidated, []);
  }),
);

it.effect("a file lease of an ortresd that is gone lapses", () =>
  Effect.gen(function* () {
    const { leases, nodeFileWrite } = yield* makeLeases;
    yield* leases.acquire({ leaseId: "a", cwd: "", lock: "library" });
    const write = yield* Effect.forkChild(nodeFileWrite("library"));
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL_MILLIS * 2);
    assert.strictEqual(yield* Fiber.join(write), "node wrote");
    assert.isFalse(yield* leases.renew("a"));
  }),
);
