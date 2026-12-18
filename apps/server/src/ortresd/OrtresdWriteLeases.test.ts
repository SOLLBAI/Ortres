import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Semaphore from "effect/Semaphore";
import * as TestClock from "effect/testing/TestClock";

import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

/** One shared-config lock for every repository, as one repository's writes see it. */
const makeLeases = Effect.gen(function* () {
  const lock = Semaphore.makeUnsafe(1);
  const invalidated: Array<string> = [];
  const leases = yield* OrtresdWriteLeases.make({
    resolveRepository: (cwd) =>
      cwd === "/not-a-repo" ? Effect.die("No supported VCS repository") : Effect.void,
    withSharedConfigLock: (_cwd, effect) => lock.withPermit(effect),
    invalidateRefs: (cwd) => Effect.sync(() => void invalidated.push(cwd)),
  });
  /** What this server's own config write does: wait for the lock. */
  const nodeWrite = lock.withPermit(Effect.succeed("node wrote"));
  return { leases, invalidated, nodeWrite };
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
