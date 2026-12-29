/**
 * The Cursor sign-in while ortresd keeps it: ortresd alone writes the saved credential, and this
 * server reads it, runs its sessions, and runs the SDK's login, which only JavaScript can.
 */
import { ProviderSetupError } from "@ortres/contracts";
import {
  loadCursorSdk,
  loginFailurePrefix,
  makeCursorAuth,
  SIGN_IN_CHANGING,
  type CursorAuth,
  type CursorAuthOptions,
} from "@ortres/provider-cursor/server/CursorAuthHost";
import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as Keeper from "./OrtresdProviderAuthKeeper.ts";

const ENDED: ReadonlySet<string> = new Set(["idle", "succeeded", "failed", "cancelled"]);

const login = (options: CursorAuthOptions) =>
  Effect.fnUntraced(function* (
    apiKeyName: string,
    answer: (value: unknown) => Effect.Effect<void>,
  ) {
    const { Cursor, InMemoryCredentialStore } = yield* Effect.try({
      try: loadCursorSdk,
      catch: () =>
        new ProviderSetupError({
          instanceId: options.instanceId,
          operation: "start",
          detail: "Could not load the Cursor SDK. Try signing in again.",
        }),
    });
    const store = new InMemoryCredentialStore();
    /** One queue for both, so that the address is answered before what the login gave. */
    const results = yield* Queue.unbounded<object>();
    yield* Effect.tryPromise({
      try: async (signal) => {
        await (options.login ?? Cursor.auth.login)({
          openBrowser: false,
          store,
          signal,
          apiKeyName,
          onLoginUrl: (url) => {
            Queue.offerUnsafe(results, { url });
          },
        });
        const credentials = await store.load();
        if (!credentials) throw new Error("Cursor login did not return credentials");
        return credentials;
      },
      catch: (cause) =>
        new ProviderSetupError({
          instanceId: options.instanceId,
          operation: "start",
          detail: loginFailurePrefix(cause) ?? "",
          cause,
        }),
    }).pipe(
      Effect.matchEffect({
        onSuccess: (credentials) => Queue.offer(results, { credentials }),
        onFailure: (error) =>
          Effect.logWarning("Cursor sign-in failed", error.cause).pipe(
            Effect.andThen(Queue.offer(results, { failed: error.detail })),
          ),
      }),
      Effect.forkScoped,
    );
    let result: object;
    do {
      result = yield* Queue.take(results);
      yield* answer(result);
    } while ("url" in result);
  }, Effect.scoped);

export const make = (services: Keeper.KeeperServices) =>
  Effect.fn("OrtresdCursorAuth.make")(function* (options: CursorAuthOptions) {
    /** Reads the saved sign-in, and keeps it once ortresd does not. */
    const local = yield* makeCursorAuth(options);
    const secrets = Option.getOrUndefined(
      yield* Effect.serviceOption(ServerSecretStore.ServerSecretStore),
    );
    const directory = secrets?.directory;
    // Records that are not in files cannot be shared.
    if (directory === undefined) return local;
    const { instanceId } = options;
    const credentialBinding = local.controller.credentialBinding!;
    const keeper = yield* Keeper.keep(services, {
      instanceId,
      credentialBinding,
      register: (registrationId) =>
        services.client["internal.providerAuth.registerCursor"]({
          registrationId,
          instanceId,
          displayName: options.displayName,
          enabled: options.enabled,
          apiKeyConfigured: local.usesApiKey,
          secretsDirectory: directory,
        }),
      agents: { onChanged: options.onChanged },
      cursorLogin: login(options),
      inProcess: Effect.succeed(local),
      controllerOf: (auth) => ({ ...auth.controller, withAccess: auth.withAccess }),
    });
    const kept = keeper.controller;
    const refuseWhileChanging = Effect.fn("OrtresdCursorAuth.refuseWhileChanging")(function* (
      operation: string,
    ) {
      if (yield* kept.isChangingCredentials) {
        return yield* new ProviderSetupError({ instanceId, operation, detail: SIGN_IN_CHANGING });
      }
    });
    // Without `respond` and `removeMethod`, which `ProviderAuthService` refuses for Cursor.
    const controller: ProviderAuthController = {
      credentialBinding,
      runsElsewhere: kept.runsElsewhere,
      isChangingCredentials: kept.isChangingCredentials,
      start: kept.start,
      complete: kept.complete,
      cancel: kept.cancel,
      logout: kept.logout,
      isLogoutPrompt: local.controller.isLogoutPrompt!,
      // A state can come before the release that lets sessions in again. Whoever sees that a
      // change ended may start one.
      subscribe: (ownerSessionId) =>
        kept
          .subscribe(ownerSessionId)
          .pipe(
            Stream.switchMap((state) =>
              ENDED.has(state.phase)
                ? Stream.fromEffect(Effect.as(keeper.opened, state))
                : Stream.succeed(state),
            ),
          ),
    };
    return {
      controller,
      readApiKey: local.readApiKey,
      requireApiKey: Effect.andThen(refuseWhileChanging("credentials"), local.requireApiKey),
      withAccess: (task) => Effect.andThen(refuseWhileChanging("session"), kept.withAccess(task)),
      usesApiKey: local.usesApiKey,
    } satisfies CursorAuth;
  });
