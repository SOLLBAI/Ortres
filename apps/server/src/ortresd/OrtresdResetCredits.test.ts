import { assert, it } from "@effect/vitest";
import { ProviderDriverKind, ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import { ProviderDriverError } from "@ortres/provider-core/server/errors";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";

import type * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdResetCredits from "./OrtresdResetCredits.ts";

const instanceId = ProviderInstanceId.make("claudeAgent");
const claim = {
  driver: "claudeAgent",
  accountKey: "/fake/claude",
  configDir: "/fake/claude",
  accountConfigPath: "/fake/claude/.claude.json",
  version: "2.1.0",
  grantId: "grant-1",
} as const;

const register = (instance: {
  readonly enabled: boolean;
  readonly banks: boolean;
  readonly confirmed?: Array<string>;
}) =>
  Effect.flatMap(OrtresdResetCredits.OrtresdResetCredits, (registry) =>
    registry.register({
      instance: () =>
        Effect.succeed({
          enabled: instance.enabled,
          ...(instance.banks
            ? {
                consumeResetCredit: () => Effect.die("never claimed for a plan"),
                resetCredit: {
                  claim: () => Effect.succeed(claim),
                  confirm: (outcome: string) =>
                    outcome === "reset"
                      ? Effect.fail(
                          new ProviderDriverError({
                            driver: ProviderDriverKind.make("claudeAgent"),
                            instanceId,
                            detail: "Stale limits.",
                          }),
                        )
                      : Effect.sync(() => void instance.confirmed?.push(outcome)),
                },
              }
            : {}),
        }),
    }),
  );

it.effect("plans a claim only for an enabled instance that banks credits", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdResetCredits.makeHandlers;
    yield* register({ enabled: false, banks: true });
    assert.deepStrictEqual(yield* handlers.providerResetCreditPlan({ instanceId }), {
      refused: { detail: "This provider is disabled." },
    });
    yield* register({ enabled: true, banks: false });
    assert.deepStrictEqual(yield* handlers.providerResetCreditPlan({ instanceId }), {
      refused: { detail: "This provider does not bank reset credits." },
    });
    yield* register({ enabled: true, banks: true });
    assert.deepStrictEqual(yield* handlers.providerResetCreditPlan({ instanceId }), { claim });
  }).pipe(Effect.provide(OrtresdResetCredits.layer)),
);

it.effect("refreshes the limits after a claim, and passes on why it could not", () =>
  Effect.gen(function* () {
    const confirmed: Array<string> = [];
    const handlers = yield* OrtresdResetCredits.makeHandlers;
    yield* register({ enabled: true, banks: true, confirmed });
    assert.deepStrictEqual(
      yield* handlers.providerResetCreditConfirm({ instanceId, outcome: "noCredit" }),
      {},
    );
    assert.deepStrictEqual(confirmed, ["noCredit"]);
    assert.deepStrictEqual(
      yield* handlers.providerResetCreditConfirm({ instanceId, outcome: "reset" }),
      { refused: { detail: "Stale limits." } },
    );
  }).pipe(Effect.provide(OrtresdResetCredits.layer)),
);

it.effect("asks ortresd once and never claims elsewhere when it does not answer", () =>
  Effect.gen(function* () {
    let asked = 0;
    const through = (answer: Effect.Effect<never, ProviderSetupError>) =>
      OrtresdResetCredits.claimThroughOrtresd({
        "internal.providerResetCredit.redeem": () =>
          Effect.suspend(() => {
            asked += 1;
            return answer;
          }),
      } as unknown as OrtresdInternal.OrtresdInternal["Service"])(instanceId, claim).pipe(
        Effect.flip,
      );
    const refused = yield* through(
      Effect.fail(
        new ProviderSetupError({
          instanceId,
          operation: "consume-reset-credit",
          detail: "Claude resets are cooling down. Try again later.",
        }),
      ),
    );
    assert.strictEqual(refused.detail, "Claude resets are cooling down. Try again later.");
    const unanswered = yield* through(Effect.die("the socket closed"));
    assert.strictEqual(
      unanswered.detail,
      "The server did not say whether the credit was redeemed. Check your limits before you try again.",
    );
    assert.strictEqual(asked, 2);
  }),
);

it.effect("refreshes the limits although the caller went away during the claim", () =>
  Effect.gen(function* () {
    const sent = yield* Deferred.make<void>();
    const answered = yield* Deferred.make<"reset">();
    const confirmed = yield* Deferred.make<string>();
    const caller = yield* Effect.forkChild(
      OrtresdResetCredits.claimAndConfirm(
        Effect.andThen(Deferred.succeed(sent, undefined), Deferred.await(answered)),
        (outcome) => Effect.asVoid(Deferred.succeed(confirmed, outcome)),
      ),
    );
    yield* Deferred.await(sent);
    yield* Fiber.interrupt(caller);
    yield* Deferred.succeed(answered, "reset");
    assert.strictEqual(yield* Deferred.await(confirmed), "reset");
  }),
);
