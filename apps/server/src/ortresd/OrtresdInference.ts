import type { InferenceServerSnapshot, ServerSettings } from "@ortres/contracts";
import { resolveServerBackgroundActivitySettings } from "@ortres/shared/backgroundActivitySettings";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import { constant } from "effect/Function";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as InferenceAdmission from "../inference/InferenceAdmission.ts";
import * as InferenceImageChecks from "../inference/InferenceImageChecks.ts";
import * as InferenceImageVerdicts from "../inference/InferenceImageVerdicts.ts";
import * as InferenceServerRegistry from "../inference/InferenceServerRegistry.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

/** What ortresd reads of the settings. It needs the API keys to reach the servers. */
const inferenceSettings = (settings: ServerSettings) =>
  OrtresdTables.wireInput({
    inferenceServers: settings.inferenceServers,
    providerHealthRefreshIntervalMs: Duration.toMillis(
      resolveServerBackgroundActivitySettings(settings).providerHealthRefreshInterval,
    ),
    secretProviders: Object.fromEntries(
      Object.entries(settings.secretProviders).map(([id, { label }]) => [id, { label }]),
    ),
  });

/** For ortresd's probes: the settings now, which can be newer than its last notice of a change. */
export const makeHandlers = Effect.gen(function* () {
  const settings = yield* Settings.ServerSettingsService;
  return {
    inferenceSettings: (_payload: unknown) =>
      settings.getSettings.pipe(
        Effect.map(inferenceSettings),
        // Null when the settings cannot be read, which is not the same as no servers.
        Effect.orElseSucceed(() => null),
      ),
  };
});

const CURRENT_TIMEOUT = Duration.seconds(10);
/** Past ortresd's own 30 s wait to start and the probes of a long list of servers. */
const REFRESH_TIMEOUT = Duration.minutes(2);
/** Past the 2 minutes a check may take, and the probe after it. */
const CHECK_TIMEOUT = Duration.minutes(4);
const RETRY = Schedule.min([Schedule.exponential("1 second"), Schedule.spaced("30 seconds")]);

/** `there`, or `orElse` when ortresd did not answer. */
const answered = <A, E, B, F>(
  there: Effect.Effect<A, E>,
  timeout: Duration.Duration,
  orElse: () => Effect.Effect<B, F>,
): Effect.Effect<A | B, F> =>
  there.pipe(
    Effect.timeout(timeout),
    Effect.catchCause((cause): Effect.Effect<B, F> =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : Effect.logWarning("ortresd did not answer for the model servers", { cause }).pipe(
            Effect.andThen(orElse()),
          ),
    ),
  );

/** Sends the settings now, which starts the registry in ortresd, and after each change. */
const sendSettings = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const settings = yield* Settings.ServerSettingsService;
  const { providerStatusCacheDir } = yield* ServerConfig.ServerConfig;
  // Subscribed before the first read, so a change during it is not missed.
  const changes = yield* settings.subscribeChanges;
  const send = settings.getSettings.pipe(
    Effect.flatMap((current) =>
      ortresd["internal.inference.settings"]({
        cacheDir: providerStatusCacheDir,
        settings: inferenceSettings(current),
      }),
    ),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : // The cause is not logged: it can hold the servers' keys.
          Effect.logWarning("Could not send the model servers' settings to ortresd").pipe(
            Effect.andThen(Effect.fail("unsent" as const)),
          ),
    ),
    Effect.retry(RETRY),
  );
  yield* Stream.concat(Stream.make(undefined), changes).pipe(
    Stream.runForEach(() => send),
    Effect.forkScoped,
  );
});

/** `InferenceServerRegistry` in ortresd, which alone probes the servers and holds what they said. */
export const layerRegistryProxy = Layer.effect(
  InferenceServerRegistry.InferenceServerRegistry,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    yield* sendSettings;
    // Stands in for an answer that does not come: "no servers" would unlink providers.
    let last: ReadonlyArray<InferenceServerSnapshot> = [];
    const remember = (snapshots: ReadonlyArray<InferenceServerSnapshot>) =>
      Effect.sync(() => {
        last = snapshots;
      });
    const known = () => Effect.sync(() => last);
    return InferenceServerRegistry.InferenceServerRegistry.of({
      current: answered(ortresd["internal.inference.current"](), CURRENT_TIMEOUT, known).pipe(
        Effect.tap(remember),
      ),
      refresh: Effect.fn("OrtresdInference.refresh")((id) =>
        answered(
          ortresd["internal.inference.refresh"](id === undefined ? {} : { id }),
          REFRESH_TIMEOUT,
          known,
        ).pipe(Effect.tap(remember)),
      ),
      // The queue is ortresd's too (`layerAdmissionProxy`), which puts it on the snapshots itself.
      publishGatewayQueue: constant(Effect.void),
      get streamChanges() {
        return Stream.suspend(() => ortresd["internal.inference.changes"]()).pipe(
          Stream.catchCause((cause) =>
            Stream.fromEffectDrain(
              Cause.hasInterruptsOnly(cause)
                ? Effect.interrupt
                : Effect.logWarning("The model server stream from ortresd failed", { cause }),
            ),
          ),
          // Each subscription begins with the snapshots now, which stand for the changes missed.
          Stream.repeat(Schedule.spaced("1 second")),
          Stream.changes,
        );
      },
    });
  }),
);

const NO_SLOT = "The server that runs model requests in turn did not answer. Try again.";

/**
 * `InferenceAdmission` in ortresd, whose image checks take slots of the same queue. A slot is held
 * by a stream. When ortresd stops answering, a running request goes on without its slot.
 */
export const layerAdmissionProxy = Layer.effect(
  InferenceAdmission.InferenceAdmission,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    return InferenceAdmission.InferenceAdmission.of({
      admit: Effect.fn("OrtresdInference.admit")(function* ({ serverId, purpose, threadId }) {
        const granted = yield* Deferred.make<void, InferenceAdmission.InferenceAdmissionError>();
        const refuse = (reason: "queue_full" | "timed_out", message: string) =>
          Deferred.fail(
            granted,
            new InferenceAdmission.InferenceAdmissionError({ reason, message }),
          );
        yield* ortresd["internal.inference.admit"]({
          serverId,
          purpose,
          ...(threadId === undefined ? {} : { threadId }),
        }).pipe(
          Stream.runForEach(() => Deferred.succeed(granted, undefined)),
          Effect.catchTag("InferenceAdmissionError", ({ reason, message }) =>
            refuse(reason, message),
          ),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logWarning("ortresd ended an inference slot", { cause }),
          ),
          Effect.ensuring(refuse("timed_out", NO_SLOT)),
          Effect.forkScoped,
        );
        yield* Deferred.await(granted);
      }),
    });
  }),
);

/** `InferenceImageChecks` in ortresd, which keeps what they find. */
export const layerImageChecksProxy = Layer.effect(
  InferenceImageChecks.InferenceImageChecks,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    return InferenceImageChecks.InferenceImageChecks.of({
      check: Effect.fn("OrtresdInference.check")((input) =>
        answered(ortresd["internal.inference.checkImages"](input), CHECK_TIMEOUT, () =>
          Effect.succeed({
            outcome: "unknown",
            detail: "The check did not finish. Try again.",
          } as const),
        ),
      ),
    });
  }),
);

/** `there` when ortresd started this server; `here` otherwise. */
const inOrtresd = <A, E, R, E2, R2>(there: Layer.Layer<A, E, R>, here: Layer.Layer<A, E2, R2>) =>
  Layer.unwrap(
    Effect.map(
      OrtresdInternal.OrtresdInternalConfig,
      Option.match({
        onNone: (): Layer.Layer<A, E | E2, R | R2> => here,
        onSome: (): Layer.Layer<A, E | E2, R | R2> => there,
      }),
    ),
  );

export const layerRegistry = inOrtresd(
  layerRegistryProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  InferenceServerRegistry.layer.pipe(Layer.provide(InferenceImageVerdicts.layer)),
);

export const layerAdmission = inOrtresd(
  layerAdmissionProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  InferenceAdmission.layer,
);

export const layerImageChecks = inOrtresd(
  layerImageChecksProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  InferenceImageChecks.layer.pipe(Layer.provide(InferenceImageVerdicts.layer)),
);
