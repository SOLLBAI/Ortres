import {
  type ServerSettings,
  UsageLimitSourceError,
  type UsageLimitSourceSnapshot,
} from "@ortres/contracts";
import { resolveServerBackgroundActivitySettings } from "@ortres/shared/backgroundActivitySettings";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as Settings from "../serverSettings.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

/** What ortresd reads of the settings. It needs the keys to reach the sources. */
const usageLimitSettings = (settings: ServerSettings) =>
  OrtresdTables.wireInput({
    usageLimitSources: settings.usageLimitSources,
    providerHealthRefreshIntervalMs: Duration.toMillis(
      resolveServerBackgroundActivitySettings(settings).providerHealthRefreshInterval,
    ),
    secretProviders: settings.secretProviders,
  });

/** For ortresd's reads: the settings now, which can be newer than its last notice of a change. */
export const makeHandlers = Effect.gen(function* () {
  const settings = yield* Settings.ServerSettingsService;
  return {
    usageLimitSettings: (_payload: unknown) =>
      settings.getSettings.pipe(
        Effect.map(usageLimitSettings),
        // Null when the settings cannot be read, which is not the same as no sources.
        Effect.orElseSucceed(() => null),
      ),
  };
});

const CURRENT_TIMEOUT = Duration.seconds(10);
/** Past ortresd's own 30 s wait to start and the reads of several slow hubs. */
const REFRESH_TIMEOUT = Duration.minutes(2);
/** Past a refresh, which a redemption waits for. */
const CONSUME_TIMEOUT = Duration.minutes(4);
const RETRY = Schedule.min([Schedule.exponential("1 second"), Schedule.spaced("30 seconds")]);

const UNANSWERED =
  "The server did not say whether the credit was redeemed. Check your limits before you try again.";

/** Sends the settings now, which starts the reads in ortresd, and after each change. */
const sendSettings = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const settings = yield* Settings.ServerSettingsService;
  // Subscribed before the first read, so a change during it is not missed.
  const changes = yield* settings.subscribeChanges;
  const send = settings.getSettings.pipe(
    Effect.flatMap((current) =>
      ortresd["internal.usageLimits.settings"]({ settings: usageLimitSettings(current) }),
    ),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : // The cause is not logged: it can hold the sources' keys.
          Effect.logWarning("Could not send the usage limit sources' settings to ortresd").pipe(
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

/** `UsageLimitSources` in ortresd, which alone reads the sources and holds what they said. */
export const layerProxy = Layer.effect(
  UsageLimitSources.UsageLimitSources,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    yield* sendSettings;
    // Stands in for an answer that does not come: "no sources" would clear every meter.
    let last: ReadonlyArray<UsageLimitSourceSnapshot> = [];
    const answered = <E>(
      there: Effect.Effect<ReadonlyArray<UsageLimitSourceSnapshot>, E>,
      timeout: Duration.Duration,
    ) =>
      there.pipe(
        Effect.timeout(timeout),
        Effect.tap((snapshots) =>
          Effect.sync(() => {
            last = snapshots;
          }),
        ),
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.logWarning("ortresd did not answer for the usage limit sources", {
                cause,
              }).pipe(Effect.andThen(Effect.sync(() => last))),
        ),
      );
    return UsageLimitSources.UsageLimitSources.of({
      current: answered(ortresd["internal.usageLimits.current"](), CURRENT_TIMEOUT),
      refresh: answered(ortresd["internal.usageLimits.refresh"](), REFRESH_TIMEOUT).pipe(
        Effect.asVoid,
      ),
      consumeResetCredit: Effect.fn("OrtresdUsageLimits.consumeResetCredit")((input) =>
        ortresd["internal.usageLimits.consume"](input).pipe(
          Effect.timeout(CONSUME_TIMEOUT),
          Effect.catchCause((cause) => {
            if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
            const refused = cause.reasons
              .filter(Cause.isFailReason)
              .map(({ error }) => error)
              .find((error) => error._tag === "UsageLimitSourceError");
            if (refused !== undefined) return Effect.fail(refused);
            return Effect.logWarning("ortresd did not answer for a reset credit", { cause }).pipe(
              Effect.andThen(Effect.fail(new UsageLimitSourceError({ detail: UNANSWERED }))),
            );
          }),
        ),
      ),
      get streamChanges() {
        return Stream.suspend(() => ortresd["internal.usageLimits.changes"]()).pipe(
          Stream.catchCause((cause) =>
            Stream.fromEffectDrain(
              Cause.hasInterruptsOnly(cause)
                ? Effect.interrupt
                : Effect.logWarning("The usage limit stream from ortresd failed", { cause }),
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

export const layer = OrtresdInternal.whenOrtresd(
  layerProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  UsageLimitSources.layer,
);
