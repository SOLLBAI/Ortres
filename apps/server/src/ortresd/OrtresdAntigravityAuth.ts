import { ProviderSetupError } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";

import { isAntigravityLogoutPrompt, type AntigravityAuth } from "../provider/AntigravityAuth.ts";
import type { AntigravityAuthHost } from "../provider/AntigravityAuthHost.ts";
import type { ProviderAuthController } from "../provider/ProviderAuthService.ts";
import { wireEnvironment } from "./OrtresdAcpSessions.ts";
import * as Keeper from "./OrtresdProviderAuthKeeper.ts";

const ENDED: ReadonlySet<string> = new Set(["idle", "succeeded", "failed", "cancelled"]);

/** The sign-in of an Antigravity instance that ortresd runs while it can. */
export const makeAntigravityHost = (
  services: Keeper.KeeperServices,
): AntigravityAuthHost["Service"] => {
  const { client } = services;
  const make: AntigravityAuthHost["Service"]["make"] = Effect.fn(
    "OrtresdProviderAuth.makeAntigravity",
  )(function* (options, inProcess) {
    const { instanceId, auth, onChanged } = options;
    const keeper = yield* Keeper.keep(services, {
      instanceId,
      credentialBinding: undefined,
      register: (registrationId) =>
        client["internal.providerAuth.registerAntigravity"]({
          registrationId,
          instanceId,
          stateDir: options.stateDir,
          authMethod: auth.authMethod,
          apiKey: auth.apiKey,
          gcpProject: auth.gcpProject,
          gcpLocation: auth.gcpLocation,
          binaryPath: options.binaryPath,
          environment: wireEnvironment(options.environment),
          executablePath: options.executablePath,
          isExecutable: options.isExecutable,
        }),
      agents: { ...Keeper.noAgents, onChanged },
      inProcess,
      controllerOf: (flow) => flow.controller,
    });
    const scope = yield* Effect.scope;

    const controller: ProviderAuthController = {
      runsElsewhere: keeper.controller.runsElsewhere,
      start: keeper.controller.start,
      respond: keeper.controller.respond,
      complete: keeper.controller.complete,
      cancel: keeper.controller.cancel,
      logout: keeper.controller.logout,
      // A state can come before the release that lets sessions in again. Whoever sees that a change
      // ended may start one.
      subscribe: (ownerSessionId) =>
        keeper.controller
          .subscribe(ownerSessionId)
          .pipe(
            Stream.switchMap((state) =>
              ENDED.has(state.phase)
                ? Stream.fromEffect(Effect.as(keeper.opened, state))
                : Stream.succeed(state),
            ),
          ),
      isLogoutPrompt: isAntigravityLogoutPrompt,
    };

    const withProcess: AntigravityAuth["withProcess"] = (stop, task) =>
      Effect.flatMap(keeper.settled, (current) =>
        current._tag === "InProcess"
          ? current.auth.withProcess(stop, task)
          : Effect.gen(function* () {
              const parent = yield* Effect.scope;
              // `stop` is for a sign-in that ends the process, not for the end of its owner.
              let owned = true;
              return yield* keeper.controller.withAccess(
                Effect.gen(function* () {
                  yield* Scope.addFinalizer(
                    parent,
                    Effect.sync(() => {
                      owned = false;
                    }),
                  );
                  yield* Effect.addFinalizer(() => (owned ? stop : Effect.void));
                  return yield* task.pipe(
                    Effect.onError(() =>
                      Effect.sync(() => {
                        owned = false;
                      }),
                    ),
                  );
                }),
              );
            }).pipe(
              Effect.catchIf(
                (error) => Keeper.isSetupError(error) && error.operation === "session",
                () =>
                  Effect.fail(
                    new ProviderSetupError({
                      instanceId,
                      operation: "startProcess",
                      detail:
                        "Antigravity sign-in or sign-out is in progress. Try again after it finishes.",
                    }),
                  ),
              ),
            ),
      );

    /** Nobody waits for it: a session that just started must not. */
    const onSignedInElsewhere = Effect.flatMap(keeper.settled, (current) =>
      current._tag === "InProcess"
        ? current.auth.onSignedInElsewhere
        : client["internal.providerAuth.signedInElsewhere"]({
            registrationId: current.registrationId,
          }).pipe(
            Effect.raceFirst(Deferred.await(current.lost)),
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.void,
            ),
            Effect.forkIn(scope),
            Effect.asVoid,
          ),
    );

    return { controller, withProcess, onSignedInElsewhere };
  });
  return { make };
};
