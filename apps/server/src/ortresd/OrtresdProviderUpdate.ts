/**
 * `server.updateProvider` that ortresd answers. This server keeps the whole update, with its
 * locks, its admission gate and its states, and hands ortresd only the program to run.
 */
import { ServerProviderUpdatedPayload, ServerProviderUpdateInput } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveSpawnCommand } from "@ortres/shared/shell";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ProviderMaintenanceRunner from "../provider/providerMaintenanceRunner.ts";

type Host = ProviderMaintenanceRunner.ProviderMaintenanceRunner["Service"];

/**
 * The update is failed once ortresd has been silent for this many ticks; it renews every 5
 * seconds. Counted, not timed, so a stall of this server does not end an update that runs.
 */
const SILENT_TICKS = 6;
const TICK = "10 seconds";
/** ortresd sends FINISH again when it lost the answer, so an ended update is kept this long. */
const KEPT = "1 minute";
const STOPPED = "Update stopped before it finished.";

/**
 * The runner is built above `layerVcs`, where ortresd's requests are served. `layerVcs` provides
 * this registry empty and `layerRegister` fills it. Until then a request dies, so ortresd hands
 * the update back.
 */
export class OrtresdProviderUpdate extends Context.Service<
  OrtresdProviderUpdate,
  {
    readonly register: (host: Host) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<Host>;
  }
>()("ortres/ortresd/OrtresdProviderUpdate") {}

export const layer = Layer.sync(OrtresdProviderUpdate, () => {
  let registered: Host | null = null;
  return {
    register: Effect.fn("OrtresdProviderUpdate.register")(function* (host: Host) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider update runner is registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdProviderUpdate;
    yield* registry.register(yield* ProviderMaintenanceRunner.ProviderMaintenanceRunner);
  }),
);

const decodeStart = Schema.decodeUnknownEffect(
  Schema.Struct({ leaseId: Schema.String, input: Schema.Unknown }),
);
const decodeInput = Schema.decodeUnknownEffect(ServerProviderUpdateInput);
const decodeRenew = Schema.decodeUnknownEffect(
  Schema.Struct({ leaseId: Schema.String, line: Schema.optionalKey(Schema.String) }),
);
const decodeFinish = Schema.decodeUnknownEffect(
  Schema.Struct({
    leaseId: Schema.String,
    result: Schema.optionalKey(
      Schema.Struct({
        stdout: Schema.String,
        stderr: Schema.String,
        exitCode: Schema.NullOr(Schema.Number),
        stdoutTruncated: Schema.Boolean,
        stderrTruncated: Schema.Boolean,
      }),
    ),
    error: Schema.optionalKey(Schema.String),
  }),
);
const encodePayload = Schema.encodeEffect(ServerProviderUpdatedPayload);

interface Update {
  silent: number;
  onProgress: ((line: string) => Effect.Effect<void>) | undefined;
  readonly result: Deferred.Deferred<
    ProviderMaintenanceRunner.ProviderMaintenanceCommandResult,
    Error
  >;
  readonly fiber: Fiber.Fiber<
    ServerProviderUpdatedPayload,
    Effect.Error<ReturnType<Host["updateProvider"]>>
  >;
}

/** What the runner ended with, as ortresd answers it. */
const answerOf = (fiber: Update["fiber"]) =>
  Fiber.await(fiber).pipe(
    Effect.flatMap((exit): Effect.Effect<object> => {
      if (Exit.isSuccess(exit)) return encodePayload(exit.value).pipe(Effect.orDie);
      const failure = exit.cause.reasons.find(Cause.isFailReason);
      if (failure === undefined) return Effect.die(Cause.squash(exit.cause));
      const { provider, reason } = failure.error;
      return Effect.succeed({ failed: { provider, reason } });
    }),
  );

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdProviderUpdate;
  const scope = yield* Effect.scope;
  const updates = new Map<string, Update>();

  return {
    /** Runs the update until it needs its program run, or until it ends without one. */
    providerUpdateStart: Effect.fn("OrtresdProviderUpdate.start")(function* (payload: unknown) {
      const { leaseId, input: raw } = yield* decodeStart(payload).pipe(Effect.orDie);
      const decoded = yield* Effect.option(decodeInput(raw));
      // Left to the server that answers it as a request of its own. Antigravity's update is an
      // installation, which ortresd may already own.
      if (decoded._tag === "None" || decoded.value.provider === "antigravity") {
        return { unsupported: true };
      }
      const host = yield* registry.host;
      const command = yield* Deferred.make<object>();
      const result = yield* Deferred.make<
        ProviderMaintenanceRunner.ProviderMaintenanceCommandResult,
        Error
      >();
      const live: Pick<Update, "silent" | "onProgress"> = { silent: 0, onProgress: undefined };
      const fiber: Update["fiber"] = yield* host
        .updateProvider(decoded.value, {
          runCommand: Effect.fnUntraced(function* (action, onProgress) {
            // Nothing is run for an ortresd that went away while the update waited its turn.
            if (yield* Deferred.isDone(result)) return yield* Deferred.await(result);
            const environment = yield* HostProcess.Environment;
            const env = action.env ? { env: action.env, extendEnv: true } : {};
            const windows = (yield* HostProcess.Platform) === "win32";
            const seen = new Set<string>();
            // Windows reads names without regard to case, and a child gets the first spelling in
            // sort order. ortresd reads them into a map, where either could win.
            const merged = Object.entries({ ...environment, ...action.env })
              .toSorted(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
              .filter((entry): entry is [string, string] => {
                if (entry[1] === undefined) return false;
                if (!windows) return true;
                const name = entry[0].toUpperCase();
                if (seen.has(name)) return false;
                seen.add(name);
                return true;
              });
            const resolved = yield* resolveSpawnCommand(action.executable, action.args, env);
            live.onProgress = onProgress;
            // Holds the provider's environment: never logged.
            yield* Deferred.succeed(command, {
              executable: action.executable,
              lockKey: action.lockKey,
              command: resolved.command,
              args: resolved.args,
              shell: resolved.shell,
              cwd: yield* HostProcess.WorkingDirectory,
              env: Object.fromEntries(merged),
            });
            return yield* Deferred.await(result);
          }),
        })
        .pipe(Effect.forkIn(scope));
      const current: Update = Object.assign(live, { result, fiber });
      updates.set(leaseId, current);

      const expire: Effect.Effect<void> = Effect.suspend(() =>
        current.silent >= SILENT_TICKS
          ? Deferred.fail(result, new Error(STOPPED)).pipe(Effect.asVoid)
          : Effect.sleep(TICK).pipe(
              Effect.andThen(Effect.sync(() => void current.silent++)),
              Effect.andThen(expire),
            ),
      );
      yield* expire.pipe(
        Effect.andThen(Fiber.await(fiber)),
        Effect.raceFirst(Fiber.await(fiber)),
        Effect.andThen(Effect.sleep(KEPT)),
        Effect.andThen(Effect.sync(() => updates.delete(leaseId))),
        Effect.forkIn(scope),
      );

      return yield* Effect.raceFirst(
        Deferred.await(command).pipe(Effect.map((run) => ({ run }))),
        answerOf(fiber),
      );
    }),
    /** ortresd is still there, with the newest line of the program if it wrote one. */
    providerUpdateRenew: Effect.fn("OrtresdProviderUpdate.renew")(function* (payload: unknown) {
      const { leaseId, line } = yield* decodeRenew(payload).pipe(Effect.orDie);
      const update = updates.get(leaseId);
      if (update === undefined) return false;
      update.silent = 0;
      if (line !== undefined && update.onProgress) yield* update.onProgress(line);
      return true;
    }),
    /** How the program ended; answers once the installation was verified. */
    providerUpdateFinish: Effect.fn("OrtresdProviderUpdate.finish")(function* (payload: unknown) {
      const { leaseId, result, error } = yield* decodeFinish(payload).pipe(Effect.orDie);
      const update = updates.get(leaseId);
      if (update === undefined) return { stopped: true };
      update.onProgress = undefined;
      yield* result === undefined
        ? Deferred.fail(update.result, new Error(error ?? "Update command failed to run."))
        : Deferred.succeed(update.result, result);
      return yield* answerOf(update.fiber);
    }),
  };
});
