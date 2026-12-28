import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";

import type { AntigravityAuth } from "../provider/AntigravityAuth.ts";
import { makeAntigravityHost } from "./OrtresdAntigravityAuth.ts";
import type * as OrtresdInternal from "./OrtresdInternal.ts";
import type * as Keeper from "./OrtresdProviderAuthKeeper.ts";
import type { ProviderAuthAsk } from "./OrtresdProviderAuthRpcs.ts";

const instanceId = ProviderInstanceId.make("antigravity");

const setup = Effect.fnUntraced(function* (ortresdThere: boolean) {
  const asks = yield* Queue.unbounded<ProviderAuthAsk, Cause.Done>();
  const answers = yield* Queue.unbounded<number>();
  const events: Array<string> = [];
  const log = (event: string) => Effect.sync(() => void events.push(event));
  const client = {
    "internal.providerAuth.registerAntigravity": () =>
      ortresdThere
        ? Stream.concat(Stream.make({ _tag: "Registered" as const }), Stream.fromQueue(asks))
        : Stream.die("no ortresd"),
    "internal.providerAuth.answer": ({ id }: { readonly id: number }) =>
      Queue.offer(answers, id).pipe(Effect.as(null)),
  } as unknown as OrtresdInternal.OrtresdInternal["Service"];
  const owner = yield* Deferred.make<Keeper.SessionOwner>();
  yield* Deferred.succeed(owner, {
    admit: (_id, _operation, _binding, close) => close,
    stopSessions: () => log("sessions stopped"),
  });
  const inProcess: AntigravityAuth = {
    controller: {
      start: () => Effect.die("unused"),
      complete: () => Effect.die("unused"),
      cancel: () => Effect.die("unused"),
      logout: () => Effect.die("unused"),
      subscribe: () => Stream.empty,
    },
    withProcess: (_stop, task) => log("in process: process").pipe(Effect.andThen(task)),
    onSignedInElsewhere: log("in process: signed in"),
  };
  const random = yield* SecureRandom.SecureRandom;
  const auth = yield* makeAntigravityHost({ client, random, owner }).make(
    {
      instanceId,
      stateDir: "/state",
      auth: { authMethod: "oauth-personal", apiKey: "", gcpProject: "", gcpLocation: "" },
      binaryPath: "",
      environment: {},
      executablePath: "/node",
      isExecutable: false,
      onChanged: (authenticated) => log(`changed ${authenticated}`),
    },
    Effect.succeed(inProcess),
  );
  const ask = (next: ProviderAuthAsk) => Queue.offer(asks, next).pipe(Effect.asVoid);
  return { auth, events, log, ask, answered: Queue.take(answers) };
});

const layer = SecureRandom.layerWebCrypto;

it.effect("keeps processes out while ortresd changes the sign-in, and stops those that run", () =>
  Effect.gen(function* () {
    const { auth, events, log, ask, answered } = yield* setup(true);
    const ended = yield* Scope.make();
    const running = yield* Scope.make();
    yield* auth.withProcess(log("stopped the ended one"), Effect.void).pipe(Scope.provide(ended));
    yield* auth.withProcess(log("stopped"), Effect.void).pipe(Scope.provide(running));
    yield* Scope.close(ended, Exit.void);
    assert.deepStrictEqual(events, []);

    yield* ask({ _tag: "Begin", id: 1, operation: "start" });
    assert.strictEqual(yield* answered, 1);
    const refused = yield* auth
      .withProcess(Effect.void, Effect.void)
      .pipe(Effect.scoped, Effect.flip);
    assert.deepStrictEqual(
      refused,
      new ProviderSetupError({
        instanceId,
        operation: "startProcess",
        detail: "Antigravity sign-in or sign-out is in progress. Try again after it finishes.",
      }),
    );
    yield* ask({ _tag: "StopSessions", id: 2 });
    assert.strictEqual(yield* answered, 2);
    assert.deepStrictEqual(events, ["sessions stopped", "stopped"]);

    yield* ask({ _tag: "Changed", id: 3, authenticated: true });
    assert.strictEqual(yield* answered, 3);
    assert.strictEqual(events.at(-1), "changed true");
    yield* Scope.close(running, Exit.void);
    assert.strictEqual(events.filter((event) => event === "stopped").length, 1);
  }).pipe(Effect.scoped, Effect.provide(layer)),
);

it.effect("signs in in this process when ortresd does not keep the sign-in", () =>
  Effect.gen(function* () {
    const { auth, events } = yield* setup(false);
    yield* auth.withProcess(Effect.void, Effect.void).pipe(Effect.scoped);
    yield* auth.onSignedInElsewhere;
    assert.deepStrictEqual(events, ["in process: process", "in process: signed in"]);
  }).pipe(Effect.scoped, Effect.provide(layer)),
);
