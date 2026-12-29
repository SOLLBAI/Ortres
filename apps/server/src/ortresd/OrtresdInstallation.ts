import { ProviderDriverKind, ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as AntigravityInstallation from "../provider/AntigravityInstallation.ts";
import * as CodexInstallation from "../provider/CodexInstallation.ts";
import * as ProviderInstallation from "../provider/providerInstallation.ts";
import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

type Driver = "codex" | "antigravity";

interface InstallationHost {
  readonly plan: ProviderInstallation.ProviderInstallation["Service"]["plan"];
  readonly changed: ProviderInstallation.ProviderInstallation["Service"]["changed"];
  readonly whileHeld: (
    driver: Driver,
    use: (leased: ReadonlyArray<string>) => Effect.Effect<void>,
  ) => Effect.Effect<void>;
  readonly execute: ProviderInstallationGate.ProviderInstallationGate["Service"]["execute"];
}

/**
 * The installations are built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this registry empty and `layerRegister`, next to the runtime, fills it. Until then a
 * request dies, so ortresd hands the work back.
 */
export class OrtresdInstallation extends Context.Service<
  OrtresdInstallation,
  {
    readonly register: (host: InstallationHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<InstallationHost>;
  }
>()("ortres/ortresd/OrtresdInstallation") {}

export const layer = Layer.sync(OrtresdInstallation, () => {
  let registered: InstallationHost | null = null;
  return {
    register: Effect.fn("OrtresdInstallation.register")(function* (host: InstallationHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider installation is registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdInstallation;
    const providerInstallation = yield* ProviderInstallation.ProviderInstallation;
    const codex = yield* CodexInstallation.CodexInstallation;
    const antigravity = yield* AntigravityInstallation.AntigravityInstallation;
    const gate = yield* ProviderInstallationGate.ProviderInstallationGate;
    yield* registry.register({
      execute: gate.execute,
      plan: providerInstallation.plan,
      changed: providerInstallation.changed,
      whileHeld: (driver, use) => (driver === "codex" ? codex : antigravity).whileHeld(use),
    });
  }),
);

const DriverName = Schema.Literals(["codex", "antigravity"]);
const decodePlan = Schema.decodeUnknownEffect(
  Schema.Struct({
    instanceId: ProviderInstanceId,
    operation: Schema.Literals(["install", "cancel-install", "observe-install", "remove-install"]),
  }),
);
const encodeSetupError = Schema.encodeEffect(ProviderSetupError);
const decodeHold = Schema.decodeUnknownEffect(
  Schema.Struct({ leaseId: Schema.String, driver: DriverName }),
);
const decodeExecution = Schema.decodeUnknownEffect(
  Schema.Struct({ leaseId: Schema.String, providerInstanceId: ProviderInstanceId }),
);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);
const decodeChanged = Schema.decodeUnknownEffect(
  Schema.Struct({ driver: DriverName, installed: Schema.Boolean }),
);

/** A session of ortresd waits this long for a running update; ortresd waits a little longer. */
const EXECUTION_WAIT = Duration.minutes(15);

/**
 * For ortresd's installs of the managed Codex and Antigravity runtimes. A hold keeps this server
 * from leasing the driver's runtime while ortresd replaces or deletes it, and says what is
 * already leased. An execution hold keeps this server from updating an instance's CLI while
 * ortresd starts it, and is not given while such an update runs.
 */
export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdInstallation;
  const scope = yield* Effect.scope;
  // One hold at a time has a driver's permit, so the driver names the hold here.
  const leasedByDriver = new Map<string, ReadonlyArray<string>>();
  // The git leases' lifecycle over another lock: `cwd` carries the driver.
  const holds = yield* OrtresdWriteLeases.make({
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_driver, effect) => effect,
    withWorkspaceLease: (_cwd, effect) => effect,
    withCheckoutLease: (driver, effect) =>
      Effect.flatMap(registry.host, (host) =>
        host.whileHeld(driver as Driver, (leased) =>
          Effect.andThen(
            Effect.sync(() => leasedByDriver.set(driver, leased)),
            effect,
          ),
        ),
      ),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  // `cwd` carries the instance.
  const executions = yield* OrtresdWriteLeases.make({
    acquireTimeout: EXECUTION_WAIT,
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_instanceId, effect) => effect,
    withWorkspaceLease: (_instanceId, effect) => effect,
    withCheckoutLease: (instanceId, effect) =>
      Effect.flatMap(registry.host, (host) =>
        host.execute(ProviderInstanceId.make(instanceId), effect),
      ),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  return {
    providerInstallPlan: (payload: unknown) =>
      decodePlan(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ instanceId, operation }) =>
          Effect.flatMap(registry.host, (host) => host.plan(instanceId, operation)),
        ),
        Effect.map((plan) => ({ plan })),
        Effect.catchTags({
          ProviderSetupError: (error) =>
            encodeSetupError(error).pipe(
              Effect.orDie,
              Effect.map((refused) => ({ refused })),
            ),
        }),
      ),
    providerInstallHold: (payload: unknown) =>
      decodeHold(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId, driver }) =>
          holds
            .acquire({ leaseId, cwd: driver, lock: "checkout" })
            .pipe(Effect.map(() => ({ leased: leasedByDriver.get(driver) ?? [] }))),
        ),
      ),
    providerInstallHoldRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.renew(leaseId)),
      ),
    providerInstallHoldRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.release(leaseId)),
      ),
    providerExecutionHold: (payload: unknown) =>
      decodeExecution(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId, providerInstanceId }) =>
          executions.acquire({ leaseId, cwd: providerInstanceId, lock: "checkout" }),
        ),
      ),
    providerExecutionHoldRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => executions.renew(leaseId)),
      ),
    providerExecutionHoldRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => executions.release(leaseId)),
      ),
    providerInstallChanged: (payload: unknown) =>
      decodeChanged(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ driver, installed }) =>
          Effect.flatMap(registry.host, (host) =>
            // Model checks start agents, which can outlast the time ortresd waits.
            host
              .changed(ProviderDriverKind.make(driver), installed)
              .pipe(Effect.ignore({ log: true }), Effect.forkIn(scope)),
          ),
        ),
        Effect.as({}),
      ),
  };
});
