import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";

/**
 * Leases ortresd holds on this server's write locks while it runs a `vcs.*`, marketplace,
 * agent asset, agent profile, keybindings or settings write itself, so writes in either process wait for each
 * other. The give-back of a git lease drops the ref caches first; a lease ortresd stops renewing lapses after `LEASE_TTL`.
 */

/** How long an acquisition waits for the lock; ortresd then hands its request back. */
const ACQUIRE_TIMEOUT = Duration.seconds(30);
/** How long a held lease lasts without a renewal; ortresd renews it every few seconds. */
export const LEASE_TTL = Duration.seconds(20);
export const LEASE_TTL_MILLIS = Duration.toMillis(LEASE_TTL);
/** At most this many give-backs of leases not yet held are remembered. */
const CANCELLED_CAPACITY = 1024;

/**
 * `none` locks nothing, nor does `repository`, which needs one; `pull` claims `remote`'s status
 * fetch as `pullCurrentBranch` does; `checkout` stays outside any `config` lease, in Node's order;
 * `workspace` takes a `cwd` that need not exist. The file locks do not read `cwd`.
 */
const FileLock = Schema.Literals(["library", "agentProfiles", "keybindings", "settings"]);
export type FileLock = typeof FileLock.Type;
export const WriteLock = Schema.Literals([
  "none",
  "repository",
  "config",
  "pull",
  "checkout",
  "workspace",
  ...FileLock.literals,
]);
export type WriteLock = typeof WriteLock.Type;

export const WriteLeaseInput = Schema.Struct({
  leaseId: Schema.String,
  cwd: Schema.String,
  lock: WriteLock,
  /** The remote a `pull` lease is for: `branch.<b>.remote`. */
  remote: Schema.optionalKey(Schema.String),
});
export type WriteLeaseInput = typeof WriteLeaseInput.Type;

export const LeaseIdInput = Schema.Struct({ leaseId: Schema.String });

/**
 * A give-back. For a `pull` lease, `ok` and `fetchedUpstreamOnly` say how the pull ended:
 * the claimed status fetch is skipped only when it succeeded with a full fetch
 * (`ok && !fetchedUpstreamOnly`, as `pullCurrentBranch` settles it). Missing, it still runs.
 */
export const ReleaseInput = Schema.Struct({
  leaseId: Schema.String,
  ok: Schema.optionalKey(Schema.Boolean),
  fetchedUpstreamOnly: Schema.optionalKey(Schema.Boolean),
});
export type ReleaseInput = typeof ReleaseInput.Type;
export type PullOutcome = Omit<ReleaseInput, "leaseId">;

const isFileLock = Schema.is(FileLock);
const hasNoRepository = (lock: WriteLock) => lock === "workspace" || isFileLock(lock);

export interface WriteLeaseDependencies {
  /** In place of `ACQUIRE_TIMEOUT`. */
  readonly acquireTimeout?: Duration.Duration;
  readonly withFileLock: (files: FileLock, effect: Effect.Effect<void>) => Effect.Effect<void>;
  /** Dies when `cwd` is not a repository this server would run the write in. */
  readonly resolveRepository: (cwd: string) => Effect.Effect<void>;
  readonly withSharedConfigLock: <A, E>(
    cwd: string,
    effect: Effect.Effect<A, E>,
  ) => Effect.Effect<A, E>;
  /** `withCheckoutLease`: the workspace lease on the real path of `cwd`'s repository root. */
  readonly withCheckoutLease: (cwd: string, effect: Effect.Effect<void>) => Effect.Effect<void>;
  /** `withWorkspaceLease` on `cwd`, as a terminal launch holds it. */
  readonly withWorkspaceLease: (cwd: string, effect: Effect.Effect<void>) => Effect.Effect<void>;
  /** Drops what this server caches of the refs of `cwd`'s repository. */
  readonly invalidateRefs: (cwd: string) => Effect.Effect<void>;
  /**
   * Claims `remote`'s queued status fetch, or waits for a running one, until the scope
   * closes; `fetchedAll` is read then. Dies when `cwd`'s repository cannot be resolved.
   */
  readonly claimStatusFetch: (
    cwd: string,
    remote: string,
    fetchedAll: () => boolean,
  ) => Effect.Effect<void, never, Scope.Scope>;
}

interface Held {
  readonly cwd: string;
  readonly lock: WriteLock;
  fiber: Fiber.Fiber<void> | null;
  renewedAt: number;
  /** Set by the give-back of a `pull` lease: its pull fetched what the status fetch would. */
  fetchedAll: boolean;
}

export interface WriteLeases {
  /** Succeeds once the lock is held; otherwise dies and holds nothing. */
  readonly acquire: (input: WriteLeaseInput) => Effect.Effect<null>;
  /** Whether the lease is still held; a renewal keeps it from expiring. */
  readonly renew: (leaseId: string) => Effect.Effect<boolean>;
  /** Drops the caches of the write, then releases the lock. A lease not yet held is cancelled. */
  readonly release: (leaseId: string, outcome?: PullOutcome) => Effect.Effect<null>;
  /** How many leases are held or being acquired. */
  readonly size: Effect.Effect<number>;
}

export const make = Effect.fn("OrtresdWriteLeases.make")(function* (
  dependencies: WriteLeaseDependencies,
) {
  const scope = yield* Effect.scope;
  const leases = new Map<string, Held>();
  const cancelled = new Set<string>();
  const ttl = LEASE_TTL_MILLIS;

  const cancel = (leaseId: string) => {
    cancelled.add(leaseId);
    if (cancelled.size > CANCELLED_CAPACITY) {
      const [oldest] = cancelled;
      if (oldest !== undefined) cancelled.delete(oldest);
    }
  };

  /** Holds until interrupted by a give-back, or until `ttl` passes without a renewal. */
  const holdUntilExpired = (lease: Held): Effect.Effect<void> =>
    Effect.sleep(LEASE_TTL).pipe(
      Effect.andThen(Clock.currentTimeMillis),
      Effect.flatMap((now) =>
        now - lease.renewedAt >= ttl
          ? Effect.logWarning("ortresd's write lease expired without a renewal", {
              lock: lease.lock,
              cwdLength: lease.cwd.length,
            })
          : holdUntilExpired(lease),
      ),
    );

  const drop = (leaseId: string, lease: Held) =>
    Effect.sync(() => {
      if (leases.get(leaseId) === lease) leases.delete(leaseId);
    });

  const acquire = Effect.fn("OrtresdWriteLeases.acquire")(function* (input: WriteLeaseInput) {
    if (leases.has(input.leaseId)) {
      return yield* Effect.die(`Write lease ${input.leaseId} is already taken`);
    }
    const remote = input.remote;
    if (input.lock === "pull" && remote === undefined) {
      return yield* Effect.die(`Write lease ${input.leaseId} is a pull lease without a remote`);
    }
    if (input.lock !== "none" && !hasNoRepository(input.lock)) {
      yield* dependencies.resolveRepository(input.cwd);
    }
    if (cancelled.delete(input.leaseId)) {
      return yield* Effect.die(`Write lease ${input.leaseId} was given back before it was held`);
    }
    const acquired = yield* Deferred.make<void>();
    const lease: Held = {
      cwd: input.cwd,
      lock: input.lock,
      fiber: null,
      renewedAt: 0,
      fetchedAll: false,
    };
    const holding = Clock.currentTimeMillis.pipe(
      Effect.flatMap((now) =>
        Effect.sync(() => {
          lease.renewedAt = now;
        }),
      ),
      Effect.andThen(Deferred.succeed(acquired, undefined)),
      Effect.andThen(holdUntilExpired(lease)),
    );
    const locked = isFileLock(input.lock)
      ? dependencies.withFileLock(input.lock, holding)
      : input.lock === "config"
        ? dependencies.withSharedConfigLock(input.cwd, holding)
        : input.lock === "checkout"
          ? dependencies.withCheckoutLease(input.cwd, holding)
          : input.lock === "workspace"
            ? dependencies.withWorkspaceLease(input.cwd, holding)
            : input.lock === "pull" && remote !== undefined
              ? // The claim settles when this scope closes: on the give-back, or when the lease lapses.
                dependencies
                  .claimStatusFetch(input.cwd, remote, () => lease.fetchedAll)
                  .pipe(Effect.andThen(holding), Effect.scoped)
              : holding;
    leases.set(input.leaseId, lease);
    lease.fiber = yield* locked.pipe(
      Effect.ensuring(drop(input.leaseId, lease)),
      Effect.forkIn(scope),
    );
    const fiber = lease.fiber;
    // A give-back while the lock is awaited ends the holder before it holds anything.
    const got = yield* Effect.raceFirst(
      Deferred.await(acquired).pipe(Effect.as(true)),
      Fiber.await(fiber).pipe(Effect.as(false)),
    ).pipe(
      Effect.timeoutOption(dependencies.acquireTimeout ?? ACQUIRE_TIMEOUT),
      Effect.onInterrupt(() => Fiber.interrupt(fiber)),
    );
    if (Option.isNone(got)) {
      yield* Fiber.interrupt(fiber);
      return yield* Effect.die(`Write lease ${input.leaseId} timed out waiting for the lock`);
    }
    if (!got.value) {
      return yield* Effect.die(`Write lease ${input.leaseId} was given back before it was held`);
    }
    return null;
  });

  const renew = (leaseId: string) =>
    Clock.currentTimeMillis.pipe(
      Effect.map((now) => {
        const lease = leases.get(leaseId);
        if (lease === undefined) return false;
        lease.renewedAt = now;
        return true;
      }),
    );

  const release = Effect.fn("OrtresdWriteLeases.release")(function* (
    leaseId: string,
    outcome: PullOutcome = {},
  ) {
    const lease = leases.get(leaseId);
    if (lease === undefined) {
      cancel(leaseId);
      return null;
    }
    lease.fetchedAll = outcome.ok === true && outcome.fetchedUpstreamOnly === false;
    // Inside the lock, as the driver drops them before its own writes give it back.
    if (!hasNoRepository(lease.lock)) yield* dependencies.invalidateRefs(lease.cwd);
    if (lease.fiber !== null) yield* Fiber.interrupt(lease.fiber);
    yield* drop(leaseId, lease);
    return null;
  });

  return {
    acquire,
    renew,
    release,
    size: Effect.sync(() => leases.size),
  } satisfies WriteLeases;
});
