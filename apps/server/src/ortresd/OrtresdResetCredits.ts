/**
 * Reset credits of provider instances while ortresd started this server. ortresd alone sends the
 * claims, so one coordinator holds each login's idempotency key. This server, which runs the
 * instances, names the claim and refreshes the limits afterwards, also for a request it answers.
 */
import {
  ProviderConsumeResetCreditOutcome,
  ProviderInstanceId,
  ProviderDriverKind,
} from "@ortres/contracts";
import type { ProviderInstance, ResetCreditClaim } from "@ortres/provider-core/server/driver";
import { ProviderDriverError } from "@ortres/provider-core/server/errors";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** Past ortresd's claim and the claims ahead of it on the same login. */
const CLAIM_TIMEOUT = Duration.minutes(4);
const UNANSWERED =
  "The server did not say whether the credit was redeemed. Check your limits before you try again.";

/** Sends one claim through ortresd; none while this server runs alone and sends its own. */
export const OrtresdResetCreditClaims = Context.Reference<
  Option.Option<
    (
      instanceId: ProviderInstanceId,
      claim: ResetCreditClaim,
    ) => Effect.Effect<ProviderConsumeResetCreditOutcome, ProviderDriverError>
  >
>("ortres/ortresd/OrtresdResetCreditClaims", { defaultValue: () => Option.none() });

export const claimThroughOrtresd =
  (client: OrtresdInternal.OrtresdInternal["Service"]) =>
  (instanceId: ProviderInstanceId, claim: ResetCreditClaim) =>
    client["internal.providerResetCredit.redeem"]({ instanceId, claim }).pipe(
      Effect.timeout(CLAIM_TIMEOUT),
      Effect.map(({ outcome }) => outcome),
      // Never claimed here instead: ortresd may have sent it.
      Effect.catchCause((cause) => {
        if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
        const refused = cause.reasons
          .filter(Cause.isFailReason)
          .map(({ error }) => error)
          .find((error) => error._tag === "ProviderSetupError");
        return Effect.fail(
          new ProviderDriverError({
            driver: ProviderDriverKind.make(claim.driver),
            instanceId,
            detail: refused?.detail ?? UNANSWERED,
          }),
        );
      }),
    );

export const layerClaims = OrtresdInternal.whenOrtresd(
  Layer.effect(
    OrtresdResetCreditClaims,
    Effect.map(OrtresdInternal.OrtresdInternal, (client) =>
      Option.some(claimThroughOrtresd(client)),
    ),
  ).pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  Layer.succeed(OrtresdResetCreditClaims, Option.none()),
);

/**
 * A claim through ortresd, then the refresh of the limits, on a fiber of their own: ortresd
 * finishes a claim whose caller went away, and the limits still have to be read.
 */
export const claimAndConfirm = <E>(
  claim: Effect.Effect<ProviderConsumeResetCreditOutcome, E>,
  confirm: (outcome: ProviderConsumeResetCreditOutcome) => Effect.Effect<void, E>,
) => claim.pipe(Effect.tap(confirm), Effect.forkDetach, Effect.flatMap(Fiber.join));

type Instance = Pick<ProviderInstance, "enabled" | "consumeResetCredit" | "resetCredit">;

interface ResetCreditHost {
  readonly instance: (instanceId: ProviderInstanceId) => Effect.Effect<Instance | undefined>;
}

/**
 * The instances are built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this registry empty and `layerRegister`, next to the runtime, fills it. Until then a
 * request dies, so ortresd hands the redemption back.
 */
export class OrtresdResetCredits extends Context.Service<
  OrtresdResetCredits,
  {
    readonly register: (host: ResetCreditHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<ResetCreditHost>;
  }
>()("ortres/ortresd/OrtresdResetCredits") {}

export const layer = Layer.sync(OrtresdResetCredits, () => {
  let registered: ResetCreditHost | null = null;
  return {
    register: Effect.fn("OrtresdResetCredits.register")(function* (host: ResetCreditHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No instances are registered for reset credits yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdResetCredits;
    const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
    yield* registry.register({ instance: instances.getInstance });
  }),
);

const decodePlan = Schema.decodeUnknownEffect(
  Schema.Struct({ instanceId: ProviderInstanceId, creditId: Schema.optionalKey(Schema.String) }),
);
const decodeConfirm = Schema.decodeUnknownEffect(
  Schema.Struct({ instanceId: ProviderInstanceId, outcome: ProviderConsumeResetCreditOutcome }),
);

const refused = (detail: string) => ({ refused: { detail } });

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdResetCredits;
  const instanceOf = (instanceId: ProviderInstanceId) =>
    Effect.flatMap(registry.host, (host) => host.instance(instanceId));
  return {
    /** The checks of `provider.consumeResetCredit` in ws.ts, then what to claim. */
    providerResetCreditPlan: Effect.fn("OrtresdResetCredits.plan")(function* (payload: unknown) {
      const { instanceId, creditId } = yield* decodePlan(payload).pipe(Effect.orDie);
      const instance = yield* instanceOf(instanceId);
      if (instance === undefined) return refused("Provider instance not found.");
      if (!instance.enabled) return refused("This provider is disabled.");
      if (instance.consumeResetCredit === undefined) {
        return refused("This provider does not bank reset credits.");
      }
      // Left out, so ortresd hands the request back.
      if (instance.resetCredit === undefined) return {};
      return { claim: yield* instance.resetCredit.claim(creditId) };
    }),
    providerResetCreditConfirm: Effect.fn("OrtresdResetCredits.confirm")(function* (
      payload: unknown,
    ) {
      const { instanceId, outcome } = yield* decodeConfirm(payload).pipe(Effect.orDie);
      const instance = yield* instanceOf(instanceId);
      return yield* (instance?.resetCredit?.confirm(outcome) ?? Effect.void).pipe(
        Effect.as({}),
        Effect.catch((error) => Effect.succeed(refused(error.detail))),
      );
    }),
  };
});
